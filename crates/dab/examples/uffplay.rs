//! Decode a raw IQ recording (.uff or plain u8 / s16 .raw) and
//! print what the receiver sees. Used for development and comparison runs.
//!
//! usage: uffplay <file> [seconds] [--sid 0xXXXX]... [--wav out.wav] [--all] [--only]
//!
//! --sid more than once: those stations from the start (comparisons: --all
//! starts the stations when the ensemble comes, which a faster receiver
//! reports later in the recording, its events going by the clock).
//!
//! --only: nothing but the station of --sid (no DLS/slides of the others in
//! the background, no data services), as the server decodes for one listener.

use magicdab_dab::receiver::{ReceiverHandle, RxCommand, RxEvent, ServiceKey};
use magicdab_dab::tables;
use magicdab_dab::Complex32;
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::time::Instant;

fn main() {
    // (RUST_LOG=info: the receiver's log, MAGICDAB_PROFILE=1 the demodulator's profile)
    env_logger::init();
    // (a file is read faster than it was sent: the TII results wait for their checks)
    if std::env::var_os("MAGICDAB_TIIWAIT").is_none() {
        std::env::set_var("MAGICDAB_TIIWAIT", "1");
    }
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: uffplay <file> [seconds] [--sid 0x...] [--wav out.wav] [--all] [--skip s] [--awgn dB]");
        return;
    }
    let path = &args[1];
    let seconds: f64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1e9);
    let mut sid: Option<u32> = None;
    let mut sids: Vec<u32> = Vec::new();
    let mut wav: Option<String> = None;
    let mut all = false;
    let mut only = false;
    let mut window: Option<(f64, f64)> = None;
    let mut skip = 0f64;
    // white noise added, its power in dB against the recording's (a weaker signal)
    let mut awgn: Option<f32> = None;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--sid" => {
                sid = u32::from_str_radix(args[i + 1].trim_start_matches("0x"), 16).ok();
                sids.extend(sid);
                i += 1;
            }
            "--wav" => {
                wav = Some(args[i + 1].clone());
                i += 1;
            }
            "--all" => all = true,
            "--skip" => {
                skip = args[i + 1].parse().unwrap();
                i += 1;
            }
            "--awgn" => {
                awgn = Some(args[i + 1].parse().unwrap());
                i += 1;
            }
            "--only" => only = true,
            // the more sensitive demodulation (the setting of the server)
            "--sensitive" => magicdab_dab::ofdm::set_sensitive(true),
            "--window" => {
                window = Some((args[i + 1].parse().unwrap(), args[i + 2].parse().unwrap()));
                i += 2;
            }
            _ => {}
        }
        i += 1;
    }

    let mut f = std::fs::File::open(path).expect("open file");
    let mut header = vec![0u8; 2048];
    f.read_exact(&mut header).unwrap();
    let mut s16 = false;
    let offset = if header.starts_with(b"<?xml") {
        let txt = String::from_utf8_lossy(&header);
        s16 = txt.contains("Bits=\"16\"");
        let off = txt.split("Offset=\"").nth(1).and_then(|s| s.split('"').next()).and_then(|s| s.parse().ok()).unwrap_or(2048);
        println!(
            "UFF header: {}",
            txt.lines().filter(|l| l.contains("Frequency") || l.contains("Time")).collect::<Vec<_>>().join(" | ").trim()
        );
        off
    } else {
        0
    };
    use std::io::Seek;
    let skip_bytes = (skip * 2_048_000.0) as u64 * if s16 { 4 } else { 2 };
    f.seek(std::io::SeekFrom::Start(offset + skip_bytes)).unwrap();

    let started = Instant::now();
    let rx = ReceiverHandle::start();
    if only {
        rx.send(RxCommand::BackgroundPad(false));
        rx.send(RxCommand::DataServices(false));
    }
    for &s in &sids {
        rx.send(RxCommand::StartService(ServiceKey { sid: s, scids: 0 }));
    }
    let mut first_audio: HashMap<u32, f64> = HashMap::new();
    let total_samples = (seconds * 2_048_000.0) as u64;
    let queue = rx.queue.clone();
    let reader = std::thread::spawn(move || {
        let mut buf = vec![0u8; 65536];
        let mut samples = Vec::with_capacity(32768);
        let mut sent = 0u64;
        let mut noise_std: Option<f32> = None;
        let mut rng = 0x9E37_79B9u32;
        let mut uniform = move || {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            (rng as f32 + 1.0) / (u32::MAX as f32 + 2.0)
        };
        while sent < total_samples {
            let n = match f.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            samples.clear();
            if s16 {
                for c in buf[..n].chunks_exact(4) {
                    let i = i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0;
                    let q = i16::from_le_bytes([c[2], c[3]]) as f32 / 32768.0;
                    samples.push(Complex32::new(i, q));
                }
            } else {
                for c in buf[..n].chunks_exact(2) {
                    samples.push(Complex32::new((c[0] as f32 - 127.5) / 127.5, (c[1] as f32 - 127.5) / 127.5));
                }
            }
            if let Some(db) = awgn {
                let std = *noise_std.get_or_insert_with(|| {
                    let p = samples.iter().map(|s| s.norm_sqr()).sum::<f32>() / samples.len().max(1) as f32;
                    (p * 10f32.powf(db / 10.0) / 2.0).sqrt()
                });
                for s in samples.iter_mut() {
                    // (Box-Muller: two normal values from two uniform ones)
                    let (u1, u2) = (uniform(), uniform());
                    let r = (-2.0 * u1.ln()).sqrt() * std;
                    let a = std::f32::consts::TAU * u2;
                    *s += Complex32::new(r * a.cos(), r * a.sin());
                }
            }
            while queue.len() > 1_500_000 {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            queue.push(&samples);
            sent += samples.len() as u64;
        }
        // let the receiver drain
        while queue.len() > 200_000 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    });

    let mut ensemble = None;
    let mut labels = BTreeMap::new();
    let mut started_services = sids.clone();
    let mut wav_data: Vec<i16> = Vec::new();
    let mut last_signal = None;
    // (the mean SNR of the recording, while synchronised)
    let (mut snr_sum, mut snr_n) = (0f64, 0u32);
    // (the SNR of the control of the gain, and what the points of the FIC show)
    let (mut raw_sum, mut mer_sum, mut ber_sum) = (0f64, 0f64, 0f64);
    let mut cochannel_seen: Vec<u16> = Vec::new();
    let mut interference_seen = false;
    let mut ecc_seen: Vec<String> = Vec::new();
    // FIB counters (total, errors, recovered) at the start and the end of --window
    let mut fib_win: (Option<(u64, u64, u64)>, Option<(u64, u64, u64)>) = (None, None);
    let mut tii_hist: BTreeMap<(u8, u8), (u32, f32)> = BTreeMap::new();
    // own SNR from TII next to the multiplex SNR, per code: (n, sum own, sum mux)
    let mut tii_snr: BTreeMap<(u8, u8), (u32, f64, f64)> = BTreeMap::new();
    let mut stats = BTreeMap::new();
    let mut stat_series: Vec<(u64, magicdab_dab::audio::AudioStats)> = Vec::new();
    let mut formats = BTreeMap::new();
    let mut slides = 0;
    let mut audio_samples: BTreeMap<u32, usize> = BTreeMap::new();
    loop {
        match rx.events.recv_timeout(std::time::Duration::from_millis(500)) {
            Ok(ev) => match ev {
                RxEvent::Signal(s) => {
                    if std::env::var("FIBLOG").is_ok() {
                        if let Some(prev) = &last_signal {
                            let p: &magicdab_dab::receiver::SignalInfo = prev;
                            if s.fib_errors > p.fib_errors {
                                println!(
                                    "frame {:5} fib errors +{} snr {:.1} off {:.1}",
                                    s.frames,
                                    s.fib_errors - p.fib_errors,
                                    s.snr,
                                    s.freq_offset
                                );
                            }
                        }
                    }
                    if s.interference != interference_seen {
                        println!(
                            "frame {} ({:.1} s): {} (SNR {:.1}, raw {:.1}, MER {:.1}, FIBs lost {:.0} %)",
                            s.frames,
                            s.frames as f64 * 0.096,
                            if s.interference {
                                "a strong signal that cannot be decoded (another multiplex?)"
                            } else {
                                "interference gone"
                            },
                            s.snr,
                            s.snr_raw,
                            s.mer,
                            100.0 * s.fib_error_rate
                        );
                        interference_seen = s.interference;
                    }
                    if !s.cochannel.is_empty() && cochannel_seen.is_empty() {
                        println!("frame {}: two multiplexes on the channel: {:04X?}", s.frames, s.cochannel);
                        cochannel_seen = s.cochannel.clone();
                    }
                    if s.synced {
                        snr_sum += s.snr as f64;
                        raw_sum += s.snr_raw as f64;
                        mer_sum += s.mer as f64;
                        ber_sum += s.fic_ber as f64;
                        snr_n += 1;
                    }
                    if let Some(w) = window {
                        let t = s.frames as f64 * 0.096;
                        let c = (s.fib_total, s.fib_errors, s.fib_recovered);
                        if t >= w.0 && fib_win.0.is_none() {
                            fib_win.0 = Some(c);
                        }
                        if t <= w.1 {
                            fib_win.1 = Some(c);
                        }
                    }
                    last_signal = Some(s)
                }
                RxEvent::Ensemble(e, _) => {
                    // (ECCLOG: the ensemble's ECC and LTO and each service's ECC as they change)
                    if std::env::var("ECCLOG").is_ok() {
                        let t = last_signal.as_ref().map(|s: &magicdab_dab::receiver::SignalInfo| s.frames).unwrap_or(0) as f64 * 0.096;
                        let now: Vec<String> =
                            std::iter::once(format!("ensemble ECC {:02X?} LTO {:?} services {}", e.ecc, e.lto, e.services.len()))
                                .chain(e.services.values().map(|s| format!("{:04X}={:02X?}", s.sid, s.ecc)))
                                .collect();
                        if now != ecc_seen {
                            println!("{t:6.1} s {}", now.join(" "));
                            ecc_seen = now;
                        }
                    }
                    if e.eid.is_some() {
                        for (s_id, s) in &e.services {
                            let want = all || sids.contains(s_id);
                            if want && s.is_audio() && !started_services.contains(s_id) {
                                if std::env::var("STARTLOG").is_ok() {
                                    let frames = last_signal.as_ref().map(|s: &magicdab_dab::receiver::SignalInfo| s.frames).unwrap_or(0);
                                    println!("start {s_id:04X} at frame {frames} ({:.1} s of signal)", frames as f64 * 0.096);
                                }
                                started_services.push(*s_id);
                                rx.send(RxCommand::StartService(ServiceKey { sid: *s_id, scids: 0 }));
                            }
                        }
                        ensemble = Some(e);
                    }
                }
                RxEvent::Label { key, label } => {
                    labels.insert(key.sid, label);
                }
                RxEvent::Audio { key, pcm } => {
                    *audio_samples.entry(key.sid).or_default() += pcm.len() / 2;
                    if Some(key.sid) == sid && wav.is_some() {
                        wav_data.extend(pcm.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16));
                    }
                }
                RxEvent::AudioFormat { key, format, .. } => {
                    formats.insert(key.sid, format);
                }
                RxEvent::Reconfig { flags, in_ms, changes } => {
                    let frames = last_signal.as_ref().map(|s: &magicdab_dab::receiver::SignalInfo| s.frames).unwrap_or(0);
                    match in_ms {
                        Some(ms) => println!("frame {frames}: reconfiguration announced (flags {flags}) in {ms} ms"),
                        None => println!(
                            "frame {frames} ({:.2} s of signal): reconfiguration done: {}",
                            frames as f64 * 0.096,
                            changes.join("; ")
                        ),
                    }
                }
                RxEvent::Stats { key, stats: s, frame } => {
                    // (every 10 frames: the first access unit within a second)
                    if s.au_ok > 0 {
                        if let std::collections::hash_map::Entry::Vacant(e) = first_audio.entry(key.sid) {
                            e.insert(frame as f64 * 0.096);
                            println!("first audio {:04X} at frame {frame} ({:.1} s of signal)", key.sid, frame as f64 * 0.096);
                        }
                    }
                    if Some(key.sid) == sid {
                        stat_series.push((frame, s.clone()));
                    }
                    if std::env::var("AULOG").is_ok() && Some(key.sid) == sid {
                        let prev: magicdab_dab::audio::AudioStats = stats.get(&key.sid).cloned().unwrap_or_default();
                        println!(
                            "frame {frame} ({:.2} s of signal) after {:.1}s: superframes {} au_ok {} au_err +{} rs_uncorr +{} rs_corr +{}",
                            frame as f64 * 0.096,
                            started.elapsed().as_secs_f64(),
                            s.superframes,
                            s.au_ok,
                            s.au_errors - prev.au_errors,
                            s.rs_uncorrectable - prev.rs_uncorrectable,
                            s.rs_corrected_bytes - prev.rs_corrected_bytes
                        );
                    }
                    stats.insert(key.sid, s);
                }
                RxEvent::Tii { codes, pairs } => {
                    if std::env::var("TIIDUMP").is_ok() {
                        let mut sorted = pairs.clone();
                        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
                        let med = sorted[96].max(1e-9);
                        let row: Vec<String> = pairs.iter().map(|p| format!("{:.0}", 10.0 * (p / med).log10())).collect();
                        println!("TII pairs dB over median: {}", row.join(" "));
                    }
                    let mux = last_signal.as_ref().map(|s: &magicdab_dab::receiver::SignalInfo| s.snr).unwrap_or(0.0);
                    if std::env::var("TIISNR").is_ok() {
                        let own: Vec<String> =
                            codes.iter().map(|c| format!("{}-{} {:.1}", c.main, c.sub, c.snr_db.unwrap_or(f32::NAN))).collect();
                        let sum: f32 = codes.iter().filter_map(|c| c.snr_db).map(|v| 10f32.powf(v / 10.0)).sum();
                        println!("TII snr mux {mux:.1} own sum {:.1}: {}", 10.0 * sum.log10(), own.join(", "));
                    }
                    for c in codes {
                        let e = tii_hist.entry((c.main, c.sub)).or_insert((0, 0.0));
                        e.0 += 1;
                        e.1 = c.level_db;
                        if let Some(v) = c.snr_db {
                            let e = tii_snr.entry((c.main, c.sub)).or_insert((0, 0.0, 0.0));
                            e.0 += 1;
                            e.1 += v as f64;
                            e.2 += mux as f64;
                        }
                    }
                }
                RxEvent::XpadObject { key, app_type, object } => {
                    slides += 1;
                    println!(
                        "XPAD object sid {:04X} app {} '{}' {} bytes type {}/{}",
                        key.sid,
                        app_type,
                        object.content_name,
                        object.body.len(),
                        object.content_type,
                        object.content_subtype
                    );
                }
                RxEvent::DataObject { sid, scid, ua_type, object } => {
                    println!(
                        "DATA object sid {:X} scid {} ua {:#x} '{}' {} bytes type {}/{} mime {:?}",
                        sid,
                        scid,
                        ua_type,
                        object.content_name,
                        object.body.len(),
                        object.content_type,
                        object.content_subtype,
                        object.mime
                    );
                    if ua_type == 7 && object.content_type == 7 {
                        if let Some(doc) = magicdab_dab::spi::decode(&object.body, 0) {
                            let sv = magicdab_dab::spi::services(&doc);
                            println!("   SPI doc <{}> services {}", doc.name, sv.len());
                            if std::env::var("SPIXML").is_ok() {
                                let mut x = String::new();
                                doc.to_xml(&mut x, 0);
                                println!("{}", &x[..x.len().min(3000)]);
                                let raw: Vec<String> = object.body.iter().take(120).map(|b| format!("{b:02x}")).collect();
                                println!("RAW {}", raw.join(" "));
                            }
                            for s in sv.iter().take(30) {
                                println!(
                                    "     {:?} {:?} logos {:?}",
                                    s.bearers,
                                    s.medium_name,
                                    s.logos.iter().map(|l| format!("{}x{} {}", l.width, l.height, l.url)).collect::<Vec<_>>()
                                );
                            }
                        }
                    }
                }
                _ => {}
            },
            Err(_) => {
                if reader.is_finished() {
                    break;
                }
            }
        }
    }
    let elapsed = started.elapsed().as_secs_f64();

    println!("processing time {elapsed:.1}s");
    {
        // where the receiver thread's time went (CPU seconds)
        let t = rx.timing.lock();
        let ms = |d: std::time::Duration| d.as_secs_f64();
        let (ch, au) = t.services.values().fold((0.0, 0.0), |(c, a), (x, y)| (c + ms(*x), a + ms(*y)));
        println!(
            "receiver CPU {:.2}s: fic {:.2}, sub-channels {ch:.2}, audio {au:.2}, background {:.2}, data {:.2}, tii {:.2}, the rest (OFDM) {:.2}",
            ms(t.thread),
            ms(t.fic),
            ms(t.background),
            ms(t.data),
            ms(t.tii),
            ms(t.thread) - ms(t.fic) - ch - au - ms(t.background) - ms(t.data) - ms(t.tii)
        );
    }
    if let Some(s) = &last_signal {
        println!(
            "signal: synced={} snr={:.1} dB mean {:.2} dB (raw {:.2}, MER {:.2}, FIC BER {:.2e}) freq_offset={:.1} Hz FIBs={} errors={} ({:.2}%) recovered={}",
            s.synced,
            s.snr,
            snr_sum / snr_n.max(1) as f64,
            raw_sum / snr_n.max(1) as f64,
            mer_sum / snr_n.max(1) as f64,
            ber_sum / snr_n.max(1) as f64,
            s.freq_offset,
            s.fib_total,
            s.fib_errors,
            100.0 * s.fib_errors as f64 / s.fib_total.max(1) as f64,
            s.fib_recovered
        );
    }
    if let Some(e) = &ensemble {
        println!(
            "ensemble: 0x{:04X} '{}' [{}] ECC 0x{:02X} LTO {:?} services {} subchannels {} used CU {}",
            e.eid.unwrap_or(0),
            e.label.as_ref().map(|l| l.text.as_str()).unwrap_or(""),
            e.label.as_ref().map(|l| l.short.as_str()).unwrap_or(""),
            e.ecc.unwrap_or(0),
            e.lto,
            e.services.len(),
            e.subchannels.len(),
            e.used_cus()
        );
        if let Some(t) = e.time {
            println!("time: MJD {} {:02}:{:02}:{:02} UTC", t.mjd, t.hours, t.minutes, t.seconds);
        }
        for s in e.services.values() {
            let p = s.primary();
            let sc = p.and_then(|c| c.subch_id).and_then(|id| e.subchannels.get(&id));
            println!(
                "  0x{:04X} {:<16} [{:<8}] pty={:<16} {} subch={:?} {} {}kbps {} UA={:?}",
                s.sid,
                s.label.as_ref().map(|l| l.text.as_str()).unwrap_or("?"),
                s.label.as_ref().map(|l| l.short.as_str()).unwrap_or(""),
                s.pty.map(tables::pty_name).unwrap_or("-"),
                p.map(|c| if c.tmid == 0 {
                    if c.ctype == 63 {
                        "DAB+"
                    } else {
                        "DAB"
                    }
                } else {
                    "data"
                })
                .unwrap_or("?"),
                p.and_then(|c| c.subch_id),
                sc.map(|s| format!("{} start {} size {}", s.protection_label, s.start, s.size)).unwrap_or_default(),
                sc.map(|s| s.bitrate).unwrap_or(0),
                s.language.map(tables::language_name).unwrap_or(""),
                p.map(|c| c.user_apps.iter().map(|u| tables::user_app_name(u.ua_type)).collect::<Vec<_>>()).unwrap_or_default(),
            );
            if let Some(st) = stats.get(&s.sid) {
                let fmt = formats.get(&s.sid);
                println!(
                    "      audio: {} {} Hz ch={} | superframes {} AU ok {} err {} (erasures {}, list codewords {}, second decoding {} from {} codewords) | RS corrected {} ({} bits) uncorrectable {} / {} | out {:.1}s",
                    fmt.map(|f| f.codec.as_str()).unwrap_or("?"),
                    fmt.map(|f| f.sample_rate).unwrap_or(0),
                    fmt.map(|f| f.channels).unwrap_or(0),
                    st.superframes,
                    st.au_ok,
                    st.au_errors,
                    st.au_from_erasures,
                    st.rs_list_codewords,
                    st.au_from_feedback,
                    st.rs_feedback_codewords,
                    st.rs_corrected_bytes,
                    st.rs_corrected_bits,
                    st.rs_uncorrectable,
                    st.rs_codewords,
                    audio_samples.get(&s.sid).copied().unwrap_or(0) as f64 / 48000.0
                );
            }
            if let Some(l) = labels.get(&s.sid) {
                println!("      DLS: {}", l.text);
                for t in &l.tags {
                    println!("        {}: {}", t.name, t.text);
                }
            }
        }
        for s in e.services.values().filter(|s| !s.is_audio()) {
            println!(
                "  data service {:X} {:?}: {:?}",
                s.sid,
                s.label.as_ref().map(|l| l.text.clone()),
                s.components
                    .iter()
                    .map(|c| format!(
                        "tmid {} type {} subch {:?} scid {:?} addr {:?} UA {:?}",
                        c.tmid,
                        c.ctype,
                        c.subch_id,
                        c.scid,
                        c.packet_address,
                        c.user_apps.iter().map(|u| format!("{:#x}", u.ua_type)).collect::<Vec<_>>()
                    ))
                    .collect::<Vec<_>>()
            );
        }
        for l in &e.linkage {
            println!(
                "  linkage LSN {:03X} active={} hard={} intl={} oe={} key={:?} ids={:?}",
                l.lsn,
                l.active,
                l.hard,
                l.international,
                l.oe,
                l.key_sid.map(|k| format!("{k:04X}")),
                l.ids.iter().map(|i| format!("{}:{:04X}", i.kind, i.id)).collect::<Vec<_>>()
            );
        }
        for fi in &e.frequency_info {
            println!(
                "  FI id {:04X} R&M {} oe={} cont={} freqs={:?}",
                fi.id,
                fi.rm,
                fi.oe,
                fi.continuity,
                fi.frequencies.iter().map(|f| f.khz).collect::<Vec<_>>()
            );
        }
        for o in &e.oe_services {
            println!("  OE service {:04X} -> {:?}", o.sid, o.eids.iter().map(|e| format!("{e:04X}")).collect::<Vec<_>>());
        }
    }
    println!("TII codes:");
    for ((m, s), (n, lvl)) in &tii_hist {
        let own = tii_snr
            .get(&(*m, *s))
            .map(|(k, o, x)| format!(", own SNR {:.1} dB (multiplex {:.1} dB)", o / *k as f64, x / *k as f64))
            .unwrap_or_default();
        println!("  {m}-{s}: seen {n}x level {lvl:.1} dB{own}");
    }
    println!("X-PAD MOT objects: {slides}");
    // statistics in a signal time window (frames of 96 ms)
    if let (Some(w), (Some(a), Some(b))) = (window, fib_win) {
        println!("window {:.0}-{:.0}s FIBs {} errors {} recovered {}", w.0, w.1, b.0 - a.0, b.1 - a.1, b.2 - a.2);
    }
    if let Some(w) = window {
        let in_win: Vec<_> = stat_series.iter().filter(|(f, _)| (*f as f64 * 0.096) >= w.0 && (*f as f64 * 0.096) <= w.1).collect();
        if let (Some(a), Some(b)) = (in_win.first(), in_win.last()) {
            println!(
                "window {:.0}-{:.0}s: AU ok {} err {} | RS uncorrectable {} corrected bits {} | superframes {}",
                w.0,
                w.1,
                b.1.au_ok - a.1.au_ok,
                b.1.au_errors - a.1.au_errors,
                b.1.rs_uncorrectable - a.1.rs_uncorrectable,
                b.1.rs_corrected_bits - a.1.rs_corrected_bits,
                b.1.superframes - a.1.superframes
            );
        }
    }
    if let Some(path) = wav {
        let mut f = std::fs::File::create(&path).unwrap();
        let data_len = (wav_data.len() * 2) as u32;
        f.write_all(b"RIFF").unwrap();
        f.write_all(&(36 + data_len).to_le_bytes()).unwrap();
        f.write_all(b"WAVEfmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap();
        f.write_all(&2u16.to_le_bytes()).unwrap();
        f.write_all(&48000u32.to_le_bytes()).unwrap();
        f.write_all(&(48000u32 * 4).to_le_bytes()).unwrap();
        f.write_all(&4u16.to_le_bytes()).unwrap();
        f.write_all(&16u16.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_len.to_le_bytes()).unwrap();
        for s in wav_data {
            f.write_all(&s.to_le_bytes()).unwrap();
        }
        println!("wrote {path}");
    }
}
