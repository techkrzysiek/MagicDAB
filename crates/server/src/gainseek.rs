//! Gain optimiser for 8 bit tuners (RTL-SDR, rtl_tcp).
//!
//! The device's software AGC keeps the ADC level safe below a gain ceiling;
//! this module moves the ceiling by the signal quality, not by the level:
//! too much gain overloads the tuner in areas with strong transmitters (the
//! products of the overload fill the channel and look like signal to a level
//! based AGC), too little lets the tuner noise dominate.
//!
//! Without (good) reception the gain range is swept in big steps, measured
//! by the SNR seen in the depth of the null symbol, which needs no
//! synchronisation: a weak channel next to strong ones may only appear at a
//! much lower gain, one far from any only at the highest. With reception the
//! ceiling is refined by hill climbing on the demodulator SNR. The best
//! ceiling is remembered per channel.
//!
//! The AGC climbs to a higher ceiling only as far as the ADC level allows.
//! A ceiling above the gain it can use (a strong signal) comes down to that
//! gain, and a probe the gain could not get to counts as a worse one: else
//! the optimiser keeps probing a ceiling that is not the gain, and every
//! probe up throws the gain into the overload for the AGC to walk it back.
//!
//! Two gains are compared by what is decoded where that can be counted: the
//! bit errors of the FIC before its decoder. The SNR is measured against the
//! null symbol, so what distorts the signal only while it is there (a tuner
//! driven too hard by the multiplex itself, echoes longer than the guard
//! interval) is not in it: a gain may give more SNR and more errors. Without
//! errors to count the SNR decides.
//!
//! A gain below the ceiling with room left by the level is not the level's
//! doing: the AGC waits after a clip before it climbs (up to two minutes
//! after a band scan full of them). The gain goes straight back to the
//! ceiling, once a tuning, instead of the ceiling coming down to it.
//! (A channel tuned in the middle of a scan: the AGC stayed at 3.7 dB under
//! 7.7 with 28 dB of room, the ceiling learned 3.7 dB, where the R820T's
//! noise left an SNR of 4.7 dB for 18 dB at 7.7.)
//!
//! A ceiling far below the gain the level allows goes back up, in one step,
//! although the reception is good: whatever brought it down (a level since
//! gone, a burst) is not remembered for good, and at 8 bits a signal a few
//! steps of the ADC high has the ADC's resolution for its noise.
//!
//! Every change of the gain upsets the demodulator, and a weak multiplex
//! needs seconds of undisturbed reception for its FIC and its first audio:
//! after tuning, a synchronised signal whose FIC comes through keeps its gain
//! until the audio comes (`ACQUIRE`); one whose FIC does not is swept at once
//! (`STALL`). A probe that looks better is looked at again from the old
//! ceiling (A, B, A): a signal fading or growing between two measurements
//! makes the later one look better or worse. Sweeps that find nothing come
//! less and less often (`SWEEP_AGAIN_MAX`), and so does a gain found much
//! worse (`BAD_AGAIN_MAX`).

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

const SETTLE: Duration = Duration::from_millis(1500);
const MEASURE: Duration = Duration::from_secs(3);
const MIN_INTERVAL: Duration = Duration::from_secs(5);
const MAX_INTERVAL: Duration = Duration::from_secs(240);
/// SNR improvement needed to accept a probe (dB): more than the SNR of a
/// steady signal drifts between two measurements.
const ACCEPT_DB: f32 = 0.5;
/// Size of a probe step (dB).
const STEP_DB: f32 = 3.0;
/// Spacing of the levels of a sweep (dB).
const SWEEP_STEP_DB: f32 = 7.0;
/// Time a sweep level is given to take effect, and to be measured.
const SWEEP_SETTLE: Duration = Duration::from_millis(400);
const SWEEP_MEASURE: Duration = Duration::from_millis(700);
/// Without good reception for this long the gain range is swept.
const SWEEP_AFTER: Duration = Duration::from_millis(2500);
/// A sweep that found no reception is repeated after this long.
const SWEEP_AGAIN: Duration = Duration::from_secs(30);
/// SNR below which a synchronised channel is swept too, once per tuning (dB).
const POOR_SNR: f32 = 8.0;
/// A sweep for poor reception beats what the gain gave before the trouble when
/// that is this recent; later, what it gives now. Noise for 10 to 40 s at every
/// gain (an interferer near the antenna) made a sweep measure the start in the
/// noise and leave the gain far down for minutes (a log from the UK, 09.12:
/// 19.7 dB -> 0.0 dB by a sweep at SNR 1.9 dB, 18 dB before).
const GOOD_FRESH: Duration = Duration::from_secs(45);
/// SNR from which the gain is left alone (dB). DAB+ is decoded without errors
/// from about 15 dB, but a distant multiplex fades: the SNR above it is the
/// margin for its fades, worth a probe now and then. Above this nothing is
/// won, and every change of the gain of an R828D upsets the demodulator for a
/// moment (at 28.7 dB a probe cost 0.7 s of audio for an SNR of 33.3 dB).
const GOOD_SNR: f32 = 30.0;
/// Bit error ratio of the FIC from which two gains are compared by it:
/// about a hundred errors in the second it is counted over.
const BER_COUNTED: f32 = 1e-3;
/// A gain is better by the bit errors with this share of them at most. The
/// ratio of one second moves by a quarter around its mean at a steady gain
/// (measured at an SNR of 10.6 dB: 6.0e-2 to 9.2e-2 around 7.4e-2).
const BER_BETTER: f32 = 0.7;
/// Bit error ratio from which about the same one at two gains says nothing of
/// them: where the decoder gets nothing out, the errors it counts are its own.
/// (measured: 0.11 at an SNR of -9 dB, 0.14 at 3 dB, 0.10 at 6 dB with every
/// FIB good)
const BER_BLIND: f32 = 8e-2;
/// Bit error ratio from which the reception is not good whatever the SNR:
/// what an undistorted signal has at about 11 dB.
const GOOD_BER: f32 = 1e-2;
/// Room for more gain (dB, by the level: `magicdab_sdr::agc::room_db`) from
/// which a ceiling is raised although the reception is good. Measured, a
/// multiplex of a transmitter nearby at a ceiling of 0 dB learned before:
/// 3.6 steps of the ADC of signal over 0.5 of noise, an SNR of 17.5 dB with
/// 17.9 dB of room; 37.4 dB at 16.6 dB of gain.
const RISE_ROOM_DB: f32 = 10.0;
/// What a rise leaves of the room (dB): the gains of the table are nominal
/// (an R828D: 19.6 dB between its 0 and 16.6 dB), and the AGC steps down
/// 2 dB above the level it climbs to.
const RISE_MARGIN_DB: f32 = 4.0;
/// SNR from which the room is left unused (dB): nothing to win there.
const RISE_BELOW_SNR: f32 = 30.0;
/// A rise that was no better is not tried on the channel again for this long;
/// one the AGC could not climb (the level did not allow it) for the shorter time.
const RISE_AGAIN: Duration = Duration::from_secs(6 * 3600);
const RISE_AGAIN_SHORT: Duration = Duration::from_secs(1800);
/// A rise is climbed by the AGC a step at a time, as far as the ADC level
/// allows, at most this long; measured where it stopped. (measured on a weak multiplex: the
/// room of the level at 14.4 dB said 48 dB, a jump there clipped the ADC and
/// the rise "did not hold": the level does not grow with the gain alone, at the
/// top of the table the neighbours come in too, 7 -> 36 steps of the ADC
/// rms for 5.7 dB)
const RISE_CLIMB: Duration = Duration::from_secs(8);
/// SNR of a sweep level that counts as reception (dB).
const FOUND_SNR: f32 = 1.0;
/// A sweep stops going further once a level is this much worse than the best (dB).
const WORSE_DB: f32 = 3.0;
/// A probe that is `WORSE_DB` worse ends as soon as that shows in this many
/// reports, and its gain waits twice as long each time, from `MAX_INTERVAL` up
/// to this; from the start again once the reception is `WORSE_DB` poorer than
/// it was then. (measured on an FC0013, whose table has nothing between -5.4 and
/// 5.8 dB: a probe down took the SNR from 13.6 to 3 dB for 5 s, every 4 min)
const WORSE_REPORTS: u32 = 4;
const BAD_AGAIN_MAX: Duration = Duration::from_secs(6 * 3600);
/// After tuning, a synchronised signal whose FIC comes through is left at its
/// gain until its audio comes out, at most this long from the synchronisation.
/// (measured: a multiplex at an SNR of about 2 dB, synchronised at the gain learned,
/// swept 3 s after tuning and back at the same gain 4 s later; probed twice
/// within the next 15 s, the audio late)
const ACQUIRE: Duration = Duration::from_secs(10);
/// Synchronised, but fewer than `STALL_FIBS` good FIBs (recovered ones too)
/// within this long: nothing to wait for at this gain.
const STALL: Duration = Duration::from_secs(3);
const STALL_FIBS: u64 = 3;
/// A channel with a learned ceiling, or whose audio came, is swept only after
/// this long without synchronisation: a weak signal takes seconds to it, and
/// loses it for moments.
const SWEEP_AFTER_KNOWN: Duration = Duration::from_secs(4);
/// Without audio for this long a weak synchronised signal may be swept again
/// (nothing to break); while it plays only the probes move the gain.
const AUDIO_GONE: Duration = Duration::from_secs(5);
/// The wait between sweeps that found nothing doubles up to this. (measured: a
/// multiplex too weak to synchronise, swept for 10 s every 30 s, a third of
/// the time at gains that were not its own)
const SWEEP_AGAIN_MAX: Duration = Duration::from_secs(300);

/// `MAGICDAB_GAINSEEK=classic`: the optimiser as before 0.3.74 (sweeps and
/// probes from the tuning on, no second look, sweeps every 30 s), to compare.
fn smart() -> bool {
    static SMART: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SMART.get_or_init(|| {
        let classic = std::env::var("MAGICDAB_GAINSEEK").is_ok_and(|v| v == "classic");
        if classic {
            log::info!("gain: the optimiser as before 0.3.74 (MAGICDAB_GAINSEEK=classic)");
        }
        !classic
    })
}

/// A signal report for the optimiser (about 4 per second).
#[derive(Clone, Copy, Debug, Default)]
pub struct Report {
    pub synced: bool,
    /// Demodulator SNR (dB).
    pub snr: f32,
    /// SNR seen in the null symbol, also without synchronisation (dB).
    pub null_snr: f32,
    /// Bit error ratio of the FIC before its decoder, over the last second.
    pub ber: f32,
    /// Gain the device uses (its table index).
    pub gain: Option<usize>,
    /// Room the level leaves for more gain (dB), if known.
    pub room: Option<f32>,
    /// Audio of a service of the multiplex came out within the last seconds.
    pub audio: bool,
    /// Good FIBs since the tuning (recovered ones too).
    pub fibs: u64,
}

/// What a gain was measured to give.
#[derive(Clone, Copy, Debug)]
struct Quality {
    /// Demodulator SNR (dB).
    snr: f32,
    /// Bit error ratio of the FIC before its decoder.
    ber: f32,
}

impl Quality {
    /// Better than `base` by more than a steady signal differs between two
    /// measurements: by the bit errors where there are enough to count, by the
    /// SNR where there are few, or too many of both to tell them apart.
    fn better_than(&self, base: &Quality) -> bool {
        if self.ber.max(base.ber) < BER_COUNTED {
            return self.snr > base.snr + ACCEPT_DB;
        }
        let blind = self.ber.min(base.ber) >= BER_BLIND && base.ber >= self.ber * BER_BETTER;
        self.ber < base.ber * BER_BETTER || blind && self.snr > base.snr + WORSE_DB
    }

    /// Nothing to win by another gain.
    fn good(&self) -> bool {
        self.snr >= GOOD_SNR && self.ber < GOOD_BER
    }
}

impl std::fmt::Display for Quality {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "SNR {:.1} dB", self.snr)?;
        if self.ber >= BER_COUNTED {
            write!(f, ", FIC BER {:.1e}", self.ber)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Phase {
    /// Waiting before measuring the current ceiling.
    Settle(Instant),
    /// Measuring the SNR and the bit errors (`ber`) at the current ceiling,
    /// and the lowest and highest gain the device used meanwhile.
    Base { until: Instant, sum: f32, ber: f32, n: u32, lo: usize, hi: usize },
    /// Probe ceiling applied, waiting for the receiver to settle.
    ProbeSettle { until: Instant, base: Quality },
    /// Measuring at the probe ceiling; `off` once the gain was not the probe's.
    Probe { until: Instant, base: Quality, sum: f32, ber: f32, n: u32, off: bool },
    /// The probe looked better (`probe`): back at the ceiling, waiting to
    /// measure it again.
    RecheckSettle { until: Instant, base: Quality, probe: Quality },
    /// Measuring the ceiling again.
    Recheck { until: Instant, base: Quality, probe: Quality, sum: f32, ber: f32, n: u32 },
    /// Idle until the next probe.
    Wait(Instant),
}

/// A sweep over the gain range: the starting level, then the ones on one side
/// of it, then (unless they brought reception) those on the other. Below it
/// first where strong signals may hide the channel; with much room left by the
/// level nothing strong is near and it is the tuner's own noise that hides a
/// weak one: from the highest gain the level allows down.
struct Sweep {
    start: usize,
    /// The levels to come of both sides, the next one last.
    legs: [Vec<usize>; 2],
    /// Level being measured and the side it is of.
    level: usize,
    leg: usize,
    /// The first side is the one above the start, from the top.
    from_top: bool,
    measure_from: Instant,
    until: Instant,
    best: Option<(f32, usize)>,
    /// What the start level gave (its first measurement).
    at_start: Option<f32>,
    max: f32,
    reports: u32,
}

/// A gain found much worse than the ceiling.
#[derive(Clone, Copy)]
struct Bad {
    /// Not tried again before.
    until: Instant,
    wait: Duration,
    /// The poorest reception (SNR at the ceiling) it was found worse at.
    snr: f32,
}

/// A gain ceiling for the device.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ceiling {
    pub index: usize,
    /// The gain goes straight to it (a sweep level, back from a probe); else
    /// the AGC climbs to it as far as the ADC level allows.
    pub jump: bool,
}

pub struct GainSeeker {
    gains: Vec<f32>,
    channel: Option<String>,
    ceiling: usize,
    probe: usize,
    dir: i32,
    fails: u32,
    interval: Duration,
    phase: Phase,
    sweep: Option<Sweep>,
    /// Since when the reception is missing or poor.
    trouble_since: Option<Instant>,
    /// Last sweep of the channel and whether one ran since tuning.
    last_sweep: Option<Instant>,
    swept: bool,
    /// Best ceiling per channel in dB (the gain tables of devices differ).
    learned: HashMap<String, f32>,
    pub learned_dirty: bool,
    /// The probe is a rise to the gain the level allows (`RISE_ROOM_DB`).
    rising: bool,
    /// Channels where no rise is tried until a time (one was no better).
    no_rise: HashMap<String, Instant>,
    /// Gains (table index) of a channel a probe found much worse.
    bad: HashMap<(String, usize), Bad>,
    /// The gain the device reported last, and since when; when a rise began.
    gain_moved: (usize, Instant),
    rise_from: Instant,
    /// First report after tuning, and whether audio came since.
    tuned: Option<Instant>,
    heard: bool,
    /// The channel had a learned ceiling when tuned.
    known: bool,
    /// Since when the signal is not synchronised.
    lost_since: Option<Instant>,
    /// Wait before sweeping again (doubles while sweeps find nothing).
    sweep_again: Duration,
    /// Smoothed SNR of the synchronised signal (dB).
    snr_avg: Option<f32>,
    /// The smoothed SNR while it was not poor, and when (`GOOD_FRESH`).
    snr_good: Option<(f32, Instant)>,
    /// First synchronisation after tuning; good FIBs counted from a time on,
    /// and whether the last `STALL` brought too few.
    synced_at: Option<Instant>,
    fib_mark: Option<(Instant, u64)>,
    stalled: bool,
    /// Last report with audio.
    audio_at: Option<Instant>,
    /// The gain went back to the ceiling this tuning (the AGC had stayed
    /// below it with room left by the level).
    came_back: bool,
}

impl GainSeeker {
    pub fn new() -> Self {
        GainSeeker {
            gains: Vec::new(),
            channel: None,
            ceiling: 0,
            probe: 0,
            dir: -1,
            fails: 0,
            interval: MIN_INTERVAL,
            phase: Phase::Settle(Instant::now()),
            sweep: None,
            trouble_since: None,
            last_sweep: None,
            swept: false,
            learned: HashMap::new(),
            learned_dirty: false,
            rising: false,
            no_rise: HashMap::new(),
            bad: HashMap::new(),
            gain_moved: (usize::MAX, Instant::now()),
            rise_from: Instant::now(),
            tuned: None,
            heard: false,
            known: false,
            lost_since: None,
            sweep_again: SWEEP_AGAIN,
            snr_avg: None,
            snr_good: None,
            synced_at: None,
            fib_mark: None,
            stalled: false,
            audio_at: None,
            came_back: false,
        }
    }

    /// With the ceilings learned before (`gains.json` of the data folder).
    pub fn load(path: &Path) -> Self {
        let mut g = Self::new();
        if let Ok(data) = std::fs::read(path) {
            g.learned = serde_json::from_slice(&data).unwrap_or_default();
        }
        g
    }

    pub fn save(&mut self, path: &Path) {
        self.learned_dirty = false;
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_vec_pretty(&self.learned).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    /// Index of the gain closest to `db`.
    fn nearest(&self, db: f32) -> usize {
        self.gains.iter().enumerate().min_by(|a, b| (a.1 - db).abs().total_cmp(&(b.1 - db).abs())).map(|(i, _)| i).unwrap_or(0)
    }

    /// Index of the gain closest to 40 dB.
    fn default_index(&self) -> usize {
        self.nearest(40.0)
    }

    fn learn(&mut self) {
        if let Some(ch) = &self.channel {
            let db = self.gains[self.ceiling];
            if self.learned.insert(ch.clone(), db) != Some(db) {
                self.learned_dirty = true;
            }
        }
    }

    /// Remember a gain found to receive `channel` (band scan).
    pub fn learn_db(&mut self, channel: &str, db: f32) {
        if self.learned.insert(channel.to_string(), db) != Some(db) {
            self.learned_dirty = true;
        }
    }

    /// Ceiling to use for `channel` (learned or default); restarts the search.
    pub fn retune(&mut self, channel: &str, gains: &[f32]) -> Option<usize> {
        if gains.is_empty() {
            return None;
        }
        self.gains = gains.to_vec();
        self.channel = Some(channel.to_string());
        self.known = self.learned.contains_key(channel);
        self.tuned = None;
        self.heard = false;
        self.lost_since = None;
        self.sweep_again = SWEEP_AGAIN;
        self.snr_avg = None;
        self.snr_good = None;
        self.synced_at = None;
        self.fib_mark = None;
        self.stalled = false;
        self.audio_at = None;
        self.came_back = false;
        self.ceiling = match self.learned.get(channel) {
            Some(&db) => self.nearest(db),
            None => self.default_index(),
        }
        .min(gains.len() - 1);
        self.fails = 0;
        self.interval = MIN_INTERVAL;
        self.phase = Phase::Settle(Instant::now() + SETTLE);
        self.sweep = None;
        self.trouble_since = None;
        self.last_sweep = None;
        self.swept = false;
        self.rising = false;
        Some(self.ceiling)
    }

    /// Ceiling about `STEP_DB` away from the current one in direction `dir`.
    fn step(&self, dir: i32) -> Option<usize> {
        let cur = *self.gains.get(self.ceiling)?;
        let target = cur + dir as f32 * STEP_DB;
        let candidates: Vec<usize> = if dir < 0 { (0..self.ceiling).collect() } else { (self.ceiling + 1..self.gains.len()).collect() };
        // of two gains about as far from the target the nearer one (8.7 dB: 7.7, not 3.7)
        let off = |i: usize| ((self.gains[i] - target).abs() * 10.0).round();
        candidates
            .into_iter()
            .min_by(|&a, &b| off(a).total_cmp(&off(b)).then((self.gains[a] - cur).abs().total_cmp(&(self.gains[b] - cur).abs())))
    }

    /// Feed a signal report; returns a ceiling to apply.
    pub fn on_signal(&mut self, report: Report, now: Instant) -> Option<Ceiling> {
        let Report { synced, snr, null_snr, ber, gain, room, audio, fibs } = report;
        if self.gains.is_empty() || self.channel.is_none() {
            return None;
        }
        self.tuned.get_or_insert(now);
        if let Some(g) = gain.filter(|&g| g != self.gain_moved.0) {
            self.gain_moved = (g, now);
            // a rise climbing: measured once the gain stays (and the demodulator settled)
            if let (true, Phase::ProbeSettle { until, base }) = (self.rising, self.phase) {
                let until = until.max(now + SETTLE).min(self.rise_from + RISE_CLIMB + SETTLE);
                self.phase = Phase::ProbeSettle { until, base };
            }
        }
        if synced {
            self.lost_since = None;
            self.heard |= audio;
            if audio {
                self.audio_at = Some(now);
            }
            self.synced_at.get_or_insert(now);
            self.snr_avg = Some(self.snr_avg.map_or(snr, |a| a + 0.1 * (snr - a)));
            if snr >= POOR_SNR {
                self.snr_good = self.snr_avg.map(|a| (a, now));
            }
        }
        // the FIC's progress, from the synchronisation on
        if self.synced_at.is_some() {
            let (t, n) = *self.fib_mark.get_or_insert((now, fibs));
            if now.duration_since(t) >= STALL {
                self.stalled = fibs.saturating_sub(n) < STALL_FIBS;
                self.fib_mark = Some((now, fibs));
            }
        }
        if self.sweep.is_some() {
            return self.sweep_step(if synced { snr } else { null_snr }, now);
        }
        let acquiring = smart() && synced && !self.heard;
        if acquiring && !self.stalled && self.synced_at.is_some_and(|t| now.duration_since(t) < ACQUIRE) {
            // the FIC and the first audio come undisturbed; measured from then on
            self.trouble_since = None;
            self.phase = Phase::Settle(now + SETTLE);
            return None;
        }
        let again = self.last_sweep.is_none_or(|t| now.duration_since(t) >= self.sweep_again);
        // (a rise is measured to its end: a sweep would start from a gain the device is not at)
        if !synced {
            let (since, after) = if smart() {
                // (far below what the level allows: the gain learned is of other conditions)
                let trusted =
                    (self.known || self.heard) && self.gains[self.top(self.ceiling, room)] - self.gains[self.ceiling] < RISE_ROOM_DB;
                (*self.lost_since.get_or_insert(now), if trusted { SWEEP_AFTER_KNOWN } else { SWEEP_AFTER })
            } else {
                (*self.trouble_since.get_or_insert(now), SWEEP_AFTER)
            };
            if now.duration_since(since) >= after && again && !self.rising {
                // a gain that received the signal before: another one has to beat
                // what it gave then, not what is seen in the gap (a transmitter
                // back during the sweep shows at whichever level is measured then)
                let before = if smart() { self.synced_at.and(self.snr_avg) } else { None };
                return self.start_sweep(now, false, before, room);
            }
        } else if acquiring && self.stalled && !self.swept && again && !self.rising {
            // synchronised, but no FIC comes through at this gain: no use waiting
            return self.start_sweep(now, true, self.snr_avg, room);
        } else if snr < POOR_SNR {
            let since = *self.trouble_since.get_or_insert(now);
            // not while the audio plays where the gain was learned (the probes go on
            // from it, a few dB at a time); without audio for a while, nothing to
            // break: a sweep (the gain learned may be from other conditions)
            let sweep = if smart() {
                let gone = self.audio_at.is_none_or(|t| now.duration_since(t) >= AUDIO_GONE);
                // (a channel without a learned gain too: the AGC brings the default
                // down to what the level allows, the probes go on from there;
                // measured: a multiplex at 1 dB swept 2 s after its first audio, which broke off)
                gone
            } else {
                !self.swept
            };
            if now.duration_since(since) >= SWEEP_AFTER && again && sweep && !self.rising {
                // (another gain has to beat what this one gave just before; after
                // a long trouble, what it gives now)
                let before = self.snr_good.filter(|(_, t)| now.duration_since(*t) < GOOD_FRESH).map(|(s, _)| s).or(self.snr_avg);
                return self.start_sweep(now, true, before.filter(|_| smart()), room);
            }
        } else {
            self.trouble_since = None;
        }
        if !synced {
            if self.rising {
                // the step upsets the demodulator for a moment
                // (the climb may wait for the AGC: it holds back after a clip)
                let climbing = now < self.rise_from + RISE_CLIMB + SETTLE;
                if matches!(self.phase, Phase::ProbeSettle { until, .. } if now < until || climbing) {
                    return None;
                }
                return self.rise_failed(None, now);
            }
            let probing = match self.phase {
                Phase::ProbeSettle { base, .. } | Phase::Probe { base, .. } => Some(base),
                _ => None,
            };
            self.phase = Phase::Settle(now + SETTLE);
            if let Some(base) = probing {
                // the probe lost the signal: go back and try the other way next time
                self.note_bad(base.snr, now);
                self.dir = -self.dir;
                return Some(Ceiling { index: self.ceiling, jump: true });
            }
            return None;
        }
        match self.phase {
            Phase::Settle(t) | Phase::Wait(t) => {
                if now >= t {
                    let g = gain.unwrap_or(self.ceiling);
                    self.phase = Phase::Base { until: now + MEASURE, sum: 0.0, ber: 0.0, n: 0, lo: g, hi: g };
                }
            }
            Phase::Base { until, sum, ber: errors, n, lo, hi } => {
                let g = gain.unwrap_or(self.ceiling);
                let (sum, errors, n, lo, hi) = (sum + snr, errors + ber, n + 1, lo.min(g), hi.max(g));
                if now < until || n < 6 {
                    self.phase = Phase::Base { until, sum, ber: errors, n, lo, hi };
                    return None;
                }
                // below the ceiling with room left by the level: the AGC waits
                // after a clip, the level does not hold it back
                let gap = self.gains[self.ceiling] - self.gains[hi];
                if hi < self.ceiling && !self.came_back && room.is_some_and(|r| r - RISE_MARGIN_DB >= gap) {
                    log::info!(
                        "gain: back to {:.1} dB, the AGC stayed at {:.1} dB with {:.0} dB of room left by the level",
                        self.gains[self.ceiling],
                        self.gains[hi],
                        room.unwrap_or(0.0)
                    );
                    self.came_back = true;
                    self.phase = Phase::Settle(now + SETTLE);
                    return Some(Ceiling { index: self.ceiling, jump: true });
                }
                let lowered = hi < self.ceiling;
                if lowered {
                    // the ADC level allows the AGC no more (a strong signal)
                    log::info!(
                        "gain: ceiling {:.1} dB -> {:.1} dB, the most the signal level allows",
                        self.gains[self.ceiling],
                        self.gains[hi]
                    );
                    self.ceiling = hi;
                    self.learn();
                }
                let base = Quality { snr: sum / n as f32, ber: errors / n as f32 };
                if lo != hi {
                    // the AGC moved the gain meanwhile: measure again
                    self.phase = Phase::Base { until: now + MEASURE, sum: 0.0, ber: 0.0, n: 0, lo: g, hi: g };
                } else if base.good() {
                    if !lowered {
                        if let Some(c) = self.start_rise(base, room, hi, now) {
                            return Some(c);
                        }
                    }
                    // good reception: nothing to win, a probe would be heard
                    self.learn();
                    self.phase = Phase::Wait(now + MAX_INTERVAL);
                } else if let Some(c) = (!lowered).then(|| self.start_rise(base, room, hi, now)).flatten() {
                    // poor reception far below what the level allows: most of the
                    // room at once, not steps of a dB or two whose gain the noise
                    // of a 3 s measurement hides (measured: stuck at 2.7 dB, SNR
                    // 10.5 dB, for a signal giving 21 dB at 22.9 dB)
                    return Some(c);
                } else if let Some(c) = self.start_probe(base, now) {
                    return Some(c);
                }
                if lowered {
                    return Some(Ceiling { index: self.ceiling, jump: false });
                }
            }
            Phase::ProbeSettle { until, base } if self.rising => {
                if now >= until {
                    // as far as the level let the AGC climb
                    let g = gain.unwrap_or(self.probe);
                    if g <= self.ceiling + 1 {
                        // not yet: the AGC waits a while after a clip before it climbs
                        if now < self.rise_from + RISE_CLIMB {
                            return None;
                        }
                        return self.rise_failed(None, now);
                    }
                    self.probe = g;
                    self.phase = Phase::Probe { until: now + MEASURE, base, sum: 0.0, ber: 0.0, n: 0, off: false };
                    return Some(Ceiling { index: g, jump: false });
                }
            }
            Phase::ProbeSettle { until, base } => {
                if now >= until {
                    if gain.is_some_and(|g| g != self.probe) {
                        // the AGC could not take the gain there
                        return if self.rising { self.rise_failed(None, now) } else { self.probe_failed(now) };
                    }
                    self.phase = Phase::Probe { until: now + MEASURE, base, sum: 0.0, ber: 0.0, n: 0, off: false };
                }
            }
            Phase::Probe { until, base, sum, ber: errors, n, off } => {
                let (sum, errors, n) = (sum + snr, errors + ber, n + 1);
                // (a rise: the AGC a step below where it climbed to is still there)
                let off = off || gain.is_some_and(|g| if self.rising { g + 1 < self.probe } else { g != self.probe });
                if !self.rising && n >= WORSE_REPORTS && sum / (n as f32) < base.snr - WORSE_DB {
                    log::info!(
                        "gain: {:.1} dB kept, {:.1} dB was much worse ({base} -> SNR {:.1} dB)",
                        self.gains[self.ceiling],
                        self.gains[self.probe],
                        sum / n as f32
                    );
                    self.note_bad(base.snr, now);
                    return self.probe_failed(now);
                }
                if now < until || n < 6 {
                    self.phase = Phase::Probe { until, base, sum, ber: errors, n, off };
                    return None;
                }
                let s = Quality { snr: sum / n as f32, ber: errors / n as f32 };
                if self.rising {
                    if off || !s.better_than(&base) {
                        return self.rise_failed(Some((base, s)), now);
                    }
                    log::info!(
                        "gain: {:.1} dB -> {:.1} dB, the signal level left room ({base} -> {s})",
                        self.gains[self.ceiling],
                        self.gains[self.probe]
                    );
                    self.rising = false;
                    self.ceiling = self.probe;
                    self.learn();
                    self.phase = Phase::Wait(now + MIN_INTERVAL);
                    return None;
                }
                if !off && s.better_than(&base) && !smart() {
                    log::info!("gain: {:.1} dB -> {:.1} dB ({base} -> {s})", self.gains[self.ceiling], self.gains[self.probe]);
                    self.ceiling = self.probe;
                    self.learn();
                    self.fails = 0;
                    self.interval = MIN_INTERVAL;
                    return self.start_probe(s, now);
                }
                if !off && s.better_than(&base) {
                    // a second look at the ceiling before it is left
                    self.phase = Phase::RecheckSettle { until: now + SETTLE, base, probe: s };
                    return Some(Ceiling { index: self.ceiling, jump: true });
                }
                if !off {
                    log::info!(
                        "gain: {:.1} dB kept, {:.1} dB was no better ({base} -> {s})",
                        self.gains[self.ceiling],
                        self.gains[self.probe]
                    );
                }
                return self.probe_failed(now);
            }
            Phase::RecheckSettle { until, base, probe } => {
                if now >= until {
                    self.phase = Phase::Recheck { until: now + MEASURE, base, probe, sum: 0.0, ber: 0.0, n: 0 };
                }
            }
            Phase::Recheck { until, base, probe, sum, ber: errors, n } => {
                let (sum, errors, n) = (sum + snr, errors + ber, n + 1);
                if now < until || n < 6 {
                    self.phase = Phase::Recheck { until, base, probe, sum, ber: errors, n };
                    return None;
                }
                let again = Quality { snr: sum / n as f32, ber: errors / n as f32 };
                // the ceiling as it was at the time of the probe: the mean of before and after
                let mean = Quality { snr: (base.snr + again.snr) / 2.0, ber: (base.ber + again.ber) / 2.0 };
                let (from, to) = (self.gains[self.ceiling], self.gains[self.probe]);
                if !probe.better_than(&mean) {
                    log::info!("gain: {from:.1} dB kept, {to:.1} dB not better on a second look ({base} -> {probe} -> {again})");
                    return self.probe_failed(now);
                }
                log::info!("gain: {from:.1} dB -> {to:.1} dB ({base} -> {probe} -> {again})");
                self.ceiling = self.probe;
                self.learn();
                self.fails = 0;
                self.interval = MIN_INTERVAL;
                // keep going in the same direction (or back to the new ceiling)
                return self.start_probe(probe, now).or(Some(Ceiling { index: self.ceiling, jump: true }));
            }
        }
        None
    }

    /// Reception (good, or poor and far from what the level allows) at a ceiling
    /// the gain is at, with much room left by the level (`RISE_ROOM_DB`): the
    /// ceiling to try instead, most of the room up.
    fn start_rise(&mut self, base: Quality, room: Option<f32>, gain: usize, now: Instant) -> Option<Ceiling> {
        let target = self.top(self.ceiling, room);
        if target == self.ceiling || base.snr >= RISE_BELOW_SNR || gain != self.ceiling {
            return None;
        }
        let channel = self.channel.as_ref()?;
        if self.no_rise.get(channel).is_some_and(|&until| now < until) {
            return None;
        }
        self.probe = target;
        self.rising = true;
        self.rise_from = now;
        self.phase = Phase::ProbeSettle { until: now + SETTLE, base };
        Some(Ceiling { index: target, jump: false })
    }

    /// The rise was no better (`measured`: before and after), lost the signal
    /// or the AGC took the gain back: the ceiling stays, and the channel is
    /// left alone for a long time.
    fn rise_failed(&mut self, measured: Option<(Quality, Quality)>, now: Instant) -> Option<Ceiling> {
        match measured {
            Some((base, s)) => {
                log::info!("gain: {:.1} dB kept, {:.1} dB was no better ({base} -> {s})", self.gains[self.ceiling], self.gains[self.probe])
            }
            None => log::info!(
                "gain: {:.1} dB kept, {:.1} dB did not hold (the level, or the signal lost)",
                self.gains[self.ceiling],
                self.gains[self.probe]
            ),
        }
        self.rising = false;
        if let Some(ch) = &self.channel {
            self.no_rise.insert(ch.clone(), now + if measured.is_some() { RISE_AGAIN } else { RISE_AGAIN_SHORT });
        }
        self.phase = Phase::Wait(now + MAX_INTERVAL);
        Some(Ceiling { index: self.ceiling, jump: true })
    }

    /// The probe was no better, or the gain did not get there: back to the
    /// ceiling (the gain used before it) and the other way next time.
    fn probe_failed(&mut self, now: Instant) -> Option<Ceiling> {
        self.dir = -self.dir;
        self.fails += 1;
        let wait = if self.fails >= 2 {
            // both directions are worse: we are at the optimum
            self.fails = 0;
            self.learn();
            let w = self.interval;
            self.interval = (self.interval * 2).min(MAX_INTERVAL);
            w
        } else {
            // the gain back and the SNR settled before the next measurement
            SETTLE
        };
        self.phase = Phase::Wait(now + wait);
        Some(Ceiling { index: self.ceiling, jump: true })
    }

    /// The gain of the next probe in the direction `dir`, unless it was found
    /// much worse not long ago and the reception is about as good as then.
    fn probe_level(&self, base: &Quality, now: Instant) -> Option<usize> {
        let p = self.step(self.dir)?;
        let bad = self.channel.as_ref().and_then(|c| self.bad.get(&(c.clone(), p)));
        bad.is_none_or(|b| now >= b.until || base.snr < b.snr - WORSE_DB).then_some(p)
    }

    /// The gain probed was much worse than the ceiling, where the SNR was `snr`.
    fn note_bad(&mut self, snr: f32, now: Instant) {
        let Some(channel) = self.channel.clone() else { return };
        let key = (channel, self.probe);
        let (wait, snr) = match self.bad.get(&key) {
            Some(b) if snr >= b.snr - WORSE_DB => ((b.wait * 2).min(BAD_AGAIN_MAX), snr.min(b.snr)),
            _ => (MAX_INTERVAL, snr),
        };
        self.bad.insert(key, Bad { until: now + wait, wait, snr });
    }

    fn start_probe(&mut self, base: Quality, now: Instant) -> Option<Ceiling> {
        let p = self.probe_level(&base, now).or_else(|| {
            self.dir = -self.dir;
            self.probe_level(&base, now)
        });
        match p {
            Some(p) => {
                self.probe = p;
                self.phase = Phase::ProbeSettle { until: now + SETTLE, base };
                Some(Ceiling { index: p, jump: false })
            }
            None => {
                self.phase = Phase::Wait(now + self.interval);
                None
            }
        }
    }

    /// The highest gain the level allows, where it leaves much room above
    /// `from` (`RISE_ROOM_DB`), else `from`.
    fn top(&self, from: usize, room: Option<f32>) -> usize {
        let Some(room) = room.filter(|&r| r >= RISE_ROOM_DB) else { return from };
        let most = self.gains[from] + room - RISE_MARGIN_DB;
        (from + 1..self.gains.len()).take_while(|&i| self.gains[i] <= most).last().unwrap_or(from)
    }

    /// Levels `SWEEP_STEP_DB` apart from `start` towards `dir`, ending at the
    /// end of the gain table.
    fn sweep_levels(&self, start: usize, dir: f32) -> Vec<usize> {
        let (lo, hi) = (self.gains[0], self.gains[self.gains.len() - 1]);
        let mut v: Vec<usize> = Vec::new();
        let mut db = self.gains[start];
        loop {
            db += dir * SWEEP_STEP_DB;
            let i = self.nearest(db.clamp(lo, hi));
            if i == start || v.last() == Some(&i) {
                break;
            }
            v.push(i);
            if db <= lo || db >= hi {
                break;
            }
        }
        v
    }

    /// A sweep from the ceiling; `at_start`: the SNR of the synchronised signal
    /// there, measured since tuning (the first levels after tuning or a change
    /// of the gain show it worse than it is).
    fn start_sweep(&mut self, now: Instant, synced: bool, at_start: Option<f32>, room: Option<f32>) -> Option<Ceiling> {
        let start = self.ceiling;
        if synced {
            let snr = at_start.or(self.snr_avg).unwrap_or(0.0);
            log::info!("gain: weak reception at {:.1} dB (SNR {snr:.1} dB), trying other gains", self.gains[start]);
        } else {
            log::info!("gain: no reception at {:.1} dB, trying other gains", self.gains[start]);
        }
        let mut down = self.sweep_levels(start, -1.0);
        down.reverse();
        let mut up = self.sweep_levels(start, 1.0);
        let top = self.top(start, room);
        let from_top = top > start;
        let legs = if from_top {
            // (the next one last; none close to the top but the top)
            up.retain(|&i| self.gains[i] <= self.gains[top] - SWEEP_STEP_DB / 2.0);
            up.push(top);
            [up, down]
        } else {
            up.reverse();
            [down, up]
        };
        let mut sw = Sweep {
            start,
            legs,
            level: start,
            leg: 0,
            from_top,
            measure_from: now,
            until: now + SWEEP_MEASURE,
            best: at_start.map(|q| (q, start)),
            at_start,
            max: f32::MIN,
            reports: 0,
        };
        self.swept = true;
        self.last_sweep = Some(now);
        // the start known: straight to the next level
        let first = if at_start.is_some() { sw.legs[0].pop() } else { None };
        if let Some(level) = first {
            sw.level = level;
            sw.measure_from = now + SWEEP_SETTLE;
            sw.until = sw.measure_from + SWEEP_MEASURE;
        }
        self.sweep = Some(sw);
        first.map(|index| Ceiling { index, jump: true })
    }

    fn sweep_step(&mut self, quality: f32, now: Instant) -> Option<Ceiling> {
        let sw = self.sweep.as_mut()?;
        if now < sw.measure_from {
            return None;
        }
        sw.max = sw.max.max(quality);
        sw.reports += 1;
        if now < sw.until || sw.reports < 2 {
            return None;
        }
        log::debug!("gain sweep: {:.1} dB -> SNR {:.1} dB", self.gains[sw.level], sw.max);
        if sw.level == sw.start && sw.at_start.is_none() {
            sw.at_start = Some(sw.max);
        }
        // (from the top: past the best the SNR only goes down)
        let slack = if sw.from_top && sw.leg == 0 { 0.0 } else { WORSE_DB };
        let worse = sw.best.is_some_and(|(b, _)| b >= FOUND_SNR && sw.max < b - slack);
        if sw.best.is_none_or(|(b, _)| sw.max > b) {
            sw.best = Some((sw.max, sw.level));
        }
        let (best, best_level) = sw.best.unwrap();
        // (no reception yet: a level that looks a little better by the noise
        // of the measurement is none, the other side is looked at all the same)
        let found = best >= FOUND_SNR && best_level != sw.start;
        let next = if !worse && !sw.legs[sw.leg].is_empty() {
            sw.legs[sw.leg].pop()
        } else if sw.leg == 0 && !found {
            sw.leg = 1;
            sw.legs[1].pop()
        } else {
            None
        };
        if let Some(level) = next {
            sw.level = level;
            sw.measure_from = now + SWEEP_SETTLE;
            sw.until = sw.measure_from + SWEEP_MEASURE;
            sw.max = f32::MIN;
            sw.reports = 0;
            return Some(Ceiling { index: level, jump: true });
        }
        let (start, sw_at_start) = (sw.start, sw.at_start);
        self.sweep = None;
        self.phase = Phase::Settle(now + SETTLE);
        self.trouble_since = None;
        // Another level only for reception clearly better than at the start: the
        // levels are measured one after another, and a transmitter that was off
        // (switched over, restarted) comes back at whichever level is measured
        // then, mostly a low one, with an SNR of a few dB on its way to sync.
        // (measured: 22.9 dB -> 0.0 dB by a sweep at SNR 2.2 dB, 21 dB lost.)
        let at_start = sw_at_start.unwrap_or(f32::MIN);
        // (sweeps that leave the gain where it was come less and less often:
        // measured: a multiplex at an SNR of 1 dB swept every 30 s, the audio broken each time)
        let moved = best >= FOUND_SNR && best_level != start && best >= at_start + WORSE_DB;
        self.sweep_again = if moved || !smart() { SWEEP_AGAIN } else { (self.sweep_again * 2).min(SWEEP_AGAIN_MAX) };
        if moved || best >= FOUND_SNR && best_level == start && !smart() {
            log::info!("gain: {:.1} dB -> {:.1} dB by a sweep (SNR {best:.1} dB)", self.gains[start], self.gains[best_level]);
            self.ceiling = best_level;
            self.learn();
        } else if best >= FOUND_SNR && best_level == start {
            log::info!("gain: {:.1} dB kept, the best of the sweep (SNR {best:.1} dB)", self.gains[start]);
            self.ceiling = start;
            self.learn();
        } else if best >= FOUND_SNR {
            log::info!(
                "gain: {:.1} dB kept, the sweep found nothing clearly better (SNR {best:.1} dB at {:.1} dB)",
                self.gains[start],
                self.gains[best_level]
            );
            self.ceiling = start;
        } else {
            log::info!("gain: no reception at any gain, back to {:.1} dB", self.gains[start]);
            self.ceiling = start;
        }
        Some(Ceiling { index: self.ceiling, jump: true })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAINS: [f32; 29] = [
        0.0, 0.9, 1.4, 2.7, 3.7, 7.7, 8.7, 12.5, 14.4, 15.7, 16.6, 19.7, 20.7, 22.9, 25.4, 28.0, 29.7, 32.8, 33.8, 36.4, 37.2, 38.6, 40.2,
        42.1, 43.4, 43.9, 44.5, 48.0, 49.6,
    ];

    /// A report without bit errors.
    fn report(synced: bool, snr: f32, null_snr: f32, gain: Option<usize>, room: Option<f32>) -> Report {
        Report { synced, snr, null_snr, ber: 0.0, gain, room, audio: true, fibs: 0 }
    }

    /// The device: its AGC climbs a step every half second up to the ceiling
    /// and `limit` (the most gain the signal level allows), and steps back
    /// down above `limit`; a jump goes straight to the ceiling.
    struct Device {
        gain: usize,
        ceiling: usize,
        limit: usize,
        ticks: u32,
        changes: u32,
        /// Reports with the gain above `limit` after the first 30 s.
        over: u32,
    }

    impl Device {
        fn apply(&mut self, c: Ceiling) {
            self.ceiling = c.index;
            if c.jump || self.gain > c.index {
                self.set(c.index);
            }
        }

        fn set(&mut self, gain: usize) {
            if gain != self.gain {
                self.gain = gain;
                self.changes += 1;
            }
        }

        /// The room the level leaves for more gain (dB), as the device says it.
        fn room(&self) -> Option<f32> {
            Some(GAINS[self.limit] - GAINS[self.gain] + 0.5)
        }

        /// One report period (0.25 s).
        fn agc(&mut self) {
            self.ticks += 1;
            if self.ticks > 120 && self.gain > self.limit {
                self.over += 1;
            }
            if self.ticks % 2 == 0 {
                if self.gain > self.limit {
                    self.set(self.gain - 1);
                } else if self.gain < self.ceiling.min(self.limit) {
                    self.set(self.gain + 1);
                }
            }
        }
    }

    /// Run the optimiser against a reception curve (gain -> SNR, `None`
    /// without synchronisation) on a device allowing gains up to `limit`.
    fn run_device(curve: impl Fn(f32) -> Option<f32>, channel: &str, seconds: u64, limit: usize) -> (GainSeeker, Device) {
        let mut g = GainSeeker::new();
        let start = g.retune(channel, &GAINS).unwrap();
        let mut dev = Device { gain: start, ceiling: start, limit, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        let mut noise = 0x1234u32;
        for k in 0..seconds * 4 {
            noise = noise.wrapping_mul(1103515245).wrapping_add(12345);
            let jitter = ((noise >> 16) % 100) as f32 / 100.0 * 0.4 - 0.2;
            let (synced, snr, null_snr) = match curve(GAINS[dev.gain]) {
                Some(s) => (true, s + jitter, s + jitter),
                None => (false, 0.0, -10.0 + jitter),
            };
            if let Some(c) = g.on_signal(report(synced, snr, null_snr, Some(dev.gain), dev.room()), t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            dev.agc();
        }
        (g, dev)
    }

    /// The final ceiling in dB, on a device with no limit of its own.
    fn run_curve(curve: impl Fn(f32) -> Option<f32>, start_channel: &str, seconds: u64) -> f32 {
        let (g, _) = run_device(curve, start_channel, seconds, GAINS.len() - 1);
        GAINS[g.ceiling]
    }

    fn run(curve: impl Fn(f32) -> f32, start_channel: &str, seconds: u64) -> f32 {
        run_curve(|db| Some(curve(db)), start_channel, seconds)
    }

    /// A weak multiplex, synchronised at any gain but received only at a high
    /// one (its SNR by the gain: `curve`), on a channel with the ceiling
    /// `learned` and gains up to `limit` allowed by the level: seconds until an
    /// SNR over 5 dB, and the gain after two minutes.
    fn weak_multiplex(curve: impl Fn(f32) -> f32, learned: f32, limit: usize) -> (Option<f32>, f32) {
        let mut g = GainSeeker::new();
        g.learn_db("12A", learned);
        let start = g.retune("12A", &GAINS).unwrap();
        let mut dev = Device { gain: start, ceiling: start, limit, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        let (mut noise, mut fibs, mut found) = (0x1234u32, 0u64, None);
        for k in 0..120 * 4 {
            noise = noise.wrapping_mul(1103515245).wrapping_add(12345);
            let snr = curve(GAINS[dev.gain]) + ((noise >> 16) % 100) as f32 / 100.0 - 0.5;
            fibs += if snr > 3.0 { 20 } else { 0 };
            let r = Report {
                synced: k > 6,
                snr,
                null_snr: snr,
                ber: if snr > 3.0 { 0.1 } else { 0.3 },
                gain: Some(dev.gain),
                room: dev.room(),
                audio: false,
                fibs,
            };
            if snr > 5.0 {
                found.get_or_insert(k as f32 / 4.0);
            }
            if let Some(c) = g.on_signal(r, t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            dev.agc();
        }
        (found, GAINS[dev.gain])
    }

    /// The gains of an FC0013: nothing between -5.4 and 5.8 dB, nor between 7.1 and 17.9 dB.
    const FC0013: [f32; 23] =
        [-9.9, -7.3, -6.5, -6.3, -6.0, -5.8, -5.4, 5.8, 6.1, 6.3, 6.5, 6.7, 6.8, 7.0, 7.1, 17.9, 18.1, 18.2, 18.4, 18.6, 18.8, 19.1, 19.7];

    /// An FC0013 with an SNR by the gain and the second, from 5.8 dB: the SNR and
    /// the gain at every report (four a second).
    fn run_fc0013(seconds: u64, curve: impl Fn(f32, u64) -> f32) -> Vec<(f32, f32)> {
        let mut g = GainSeeker::new();
        g.learn_db("12A", 5.8);
        let start = g.retune("12A", &FC0013).unwrap();
        let mut dev = Device { gain: start, ceiling: start, limit: 14, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        let (mut noise, mut out) = (7u32, Vec::new());
        for k in 0..seconds * 4 {
            noise = noise.wrapping_mul(1103515245).wrapping_add(12345);
            let snr = curve(FC0013[dev.gain], k / 4) + ((noise >> 16) % 100) as f32 / 250.0 - 0.2;
            out.push((snr, FC0013[dev.gain]));
            let r = Report {
                synced: true,
                snr,
                null_snr: snr,
                // (measured: 0.015 at 17.8 dB, 0.043 at 10.5 dB, 0.12 at 3.3 dB)
                ber: 0.015 * 10f32.powf(-0.0626 * (snr - 17.8)),
                gain: Some(dev.gain),
                room: Some(FC0013[dev.limit] - FC0013[dev.gain] + 0.5),
                audio: snr > 5.0,
                fibs: k * 30,
            };
            if let Some(c) = g.on_signal(r, t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            dev.agc();
        }
        out
    }

    /// A gain across a gap of the table that costs the sound is not tried every few minutes.
    #[test]
    fn a_gain_much_worse_is_tried_less_and_less_often() {
        // (measured: 13.6 dB at 5.8 to 7.1 dB, 3.2 dB below the gap, 6 dB above it)
        let out = run_fc0013(4 * 3600, |g, _| {
            if g < 0.0 {
                3.2
            } else if g < 10.0 {
                13.6
            } else {
                6.0
            }
        });
        let lost = out.iter().filter(|r| r.0 < 5.0).count() as f32 / 4.0;
        assert!(lost < 20.0, "{lost} s without sound in four hours");
        assert!((5.8..=7.1).contains(&out.last().unwrap().1));
    }

    /// It is tried again at once when the reception gets poor (a strong transmitter
    /// came on near), and the way back is found when that is gone, although the
    /// reception at the low gain stays the same.
    #[test]
    fn a_gain_much_worse_is_not_given_up() {
        // (measured: 17.6 dB at 5.8 to 7.1 dB, 10.2 dB below the gap, 1.8 dB overloaded)
        let strong = 3600..7200;
        let out = run_fc0013(3 * 3600, |g, s| {
            if g < 0.0 {
                10.2
            } else if g < 10.0 && !strong.contains(&s) {
                17.6
            } else {
                1.8
            }
        });
        // (the gain most of a minute was at)
        let at = |s: usize| out[s * 4..(s + 60) * 4].iter().filter(|r| r.1 < 0.0).count() > 120;
        assert!(!at(3500), "below the gap before");
        assert!(at(3600 + 120), "not below the gap two minutes after the strong signal came");
        assert!(!at(7200 + 900), "still below the gap a quarter of an hour after it was gone");
    }

    /// Nothing strong near and a learned ceiling far too low (from a burst, or
    /// from noise that looked like a signal): the high gains are tried first.
    #[test]
    fn a_weak_signal_with_room_is_looked_for_from_the_top() {
        // (measured: 6 dB at 49.6 dB, -5 dB at 1.4 dB)
        let curve = |g: f32| -5.0 + 11.0 * ((g - 2.0) / 38.0).clamp(0.0, 1.0);
        for learned in [0.0, 1.4, 3.7, 8.7, 16.6, 28.0] {
            let (found, gain) = weak_multiplex(curve, learned, GAINS.len() - 1);
            assert!(found.is_some_and(|t| t < 7.0), "learned {learned}: found after {found:?} s");
            assert!(gain >= 36.0, "learned {learned}: {gain} dB after two minutes");
        }
    }

    /// The gains below first, where the level leaves little room; levels that
    /// only look a little better there by the noise do not end the search.
    #[test]
    fn a_sweep_that_finds_nothing_below_looks_above() {
        let curve = |g: f32| if g < 33.0 { -5.0 - (g - 28.0).abs() / 100.0 } else { 7.0 };
        let limit = GAINS.iter().position(|&g| g == 36.4).unwrap();
        let (found, gain) = weak_multiplex(curve, 28.0, limit);
        assert!(found.is_some_and(|t| t < 16.0), "found after {found:?} s");
        assert!(gain >= 33.0, "{gain} dB after two minutes");
    }

    #[test]
    fn a_gain_the_agc_holds_below_the_ceiling_is_not_learned() {
        // learned 7.7 dB; the AGC down at 3.7 dB after the
        // tuning and waiting after a clip, the level leaving 28 dB of room
        let mut g = GainSeeker::new();
        g.learn_db("11B", 7.7);
        let start = g.retune("11B", &GAINS).unwrap();
        assert_eq!(GAINS[start], 7.7);
        let mut dev = Device { gain: 4, ceiling: start, limit: 17, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        for k in 0..240u64 {
            let snr = if GAINS[dev.gain] >= 7.0 { 18.0 } else { 4.7 };
            let ber = if snr < 10.0 { 0.16 } else { 0.07 };
            let r = Report { synced: true, snr, null_snr: snr, ber, gain: Some(dev.gain), room: dev.room(), audio: true, fibs: 10 * k };
            if let Some(c) = g.on_signal(r, t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            // (the AGC does not climb of its own: it waits)
        }
        assert_eq!(GAINS[dev.gain], 7.7);
        assert_eq!(GAINS[g.ceiling], 7.7);
        assert_eq!(g.learned.get("11B"), Some(&7.7));
    }

    #[test]
    fn a_ceiling_the_level_does_not_allow_comes_down() {
        // the same, but the level leaves no room above 3.7 dB: the AGC's doing
        let mut g = GainSeeker::new();
        g.learn_db("11B", 7.7);
        let start = g.retune("11B", &GAINS).unwrap();
        let mut dev = Device { gain: 4, ceiling: start, limit: 4, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        for k in 0..120u64 {
            let r = Report {
                synced: true,
                snr: 12.0,
                null_snr: 12.0,
                ber: 0.0,
                gain: Some(dev.gain),
                room: dev.room(),
                audio: true,
                fibs: 10 * k,
            };
            if let Some(c) = g.on_signal(r, t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            dev.agc();
        }
        assert_eq!(GAINS[g.ceiling], 3.7);
    }

    #[test]
    fn finds_optimum_below_default() {
        // overload above 30 dB
        let best = run(|db| 12.0 - ((db - 30.0) / 4.0).powi(2), "11B", 300);
        assert!((best - 30.0).abs() <= 3.5, "best {best}");
    }

    #[test]
    fn finds_optimum_above_default() {
        let best = run(|db| 6.0 - ((db - 48.0) / 5.0).powi(2), "9C", 300);
        assert!(best >= 44.0, "best {best}");
    }

    #[test]
    fn stays_on_flat_curve() {
        let best = run(|_| 8.0, "12D", 300);
        assert!((best - 40.2).abs() < 4.0, "best {best}");
    }

    #[test]
    fn finds_channel_hidden_by_overload() {
        // a channel next to a strong one (measured): nothing above 30 dB,
        // poor between 20 and 30 dB, SNR 11.5 dB around 8 to 12 dB
        let curve = |db: f32| match db {
            d if d > 30.0 => None,
            d if d > 18.0 => Some(2.5),
            d if d > 5.0 => Some(11.5 - (d - 10.0).abs() * 0.1),
            _ => Some(10.5),
        };
        let best = run_curve(curve, "5A", 120);
        assert!((5.0..=16.0).contains(&best), "best {best}");
    }

    #[test]
    fn empty_channel_returns_to_start() {
        let mut g = GainSeeker::new();
        let mut ceiling = g.retune("13F", &GAINS).unwrap();
        let start = ceiling;
        let t0 = Instant::now();
        let mut changes = 0;
        for k in 0..4 * 25 {
            if let Some(c) = g.on_signal(report(false, 0.0, -10.0, Some(ceiling), None), t0 + Duration::from_millis(250 * k)) {
                ceiling = c.index;
                changes += 1;
            }
        }
        assert_eq!(ceiling, start);
        // one sweep down to 0 dB and back within 25 s, no second one yet
        assert!((5..=10).contains(&changes), "{changes} changes");
    }

    #[test]
    fn a_good_signal_is_left_alone() {
        // 32 dB at the ceiling learned, 37 dB a few dB lower: no probe for it
        let curve = |db: f32| Some(if db < 20.0 { 37.0 } else { 32.0 });
        let mut g = GainSeeker::new();
        g.learn_db("5B", 25.4);
        let start = g.retune("5B", &GAINS).unwrap();
        let mut dev = Device { gain: start, ceiling: start, limit: GAINS.len() - 1, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        for k in 0..600 * 4 {
            let snr = curve(GAINS[dev.gain]).unwrap();
            // (the level allows a few dB more, as with the AGC at its own limit)
            if let Some(c) = g.on_signal(report(true, snr, snr, Some(dev.gain), Some(3.0)), t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            dev.agc();
        }
        assert_eq!(dev.changes, 0, "the gain was changed {} times", dev.changes);
    }

    /// A channel with a ceiling learned before, on a device allowing gains up
    /// to `limit`, for `seconds`: the SNR by the gain, with the reports of the
    /// first `blind` quarters of a second after a change of the gain without
    /// synchronisation. Tuned to again at half time.
    fn run_learned(curve: impl Fn(f32) -> f32, learned: f32, limit: usize, seconds: u64, blind: u32) -> (GainSeeker, Device) {
        let mut g = GainSeeker::new();
        g.learn_db("5B", learned);
        let start = g.retune("5B", &GAINS).unwrap();
        let mut dev = Device { gain: start, ceiling: start, limit, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        let (mut changes, mut upset) = (0, 0);
        for k in 0..seconds * 4 {
            if k == seconds * 2 {
                let c = g.retune("5B", &GAINS).unwrap();
                dev.apply(Ceiling { index: c, jump: true });
            }
            if dev.changes != changes {
                changes = dev.changes;
                upset = blind;
            }
            let snr = curve(GAINS[dev.gain]);
            let synced = upset == 0;
            upset = upset.saturating_sub(1);
            let seen = if synced { (true, snr, snr) } else { (false, 0.0, -10.0) };
            if let Some(c) = g.on_signal(report(seen.0, seen.1, seen.2, Some(dev.gain), dev.room()), t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            dev.agc();
        }
        (g, dev)
    }

    /// A channel learned at `learned` dB on a device whose level allows gains up
    /// to `limit`: the SNR by the gain, or what `at(k)` says for report `k`.
    fn run_at(learned: f32, limit: usize, seconds: u64, at: impl Fn(u64, f32) -> (bool, f32)) -> (GainSeeker, Device, f32) {
        let mut g = GainSeeker::new();
        g.learn_db("5D", learned);
        let start = g.retune("5D", &GAINS).unwrap();
        let mut dev = Device { gain: start, ceiling: start, limit, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        let mut lowest = f32::MAX;
        for k in 0..seconds * 4 {
            let (synced, snr) = at(k, GAINS[dev.gain]);
            let null_snr = if synced { snr } else { 0.4 };
            if let Some(c) = g.on_signal(report(synced, snr, null_snr, Some(dev.gain), dev.room()), t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            dev.agc();
            lowest = lowest.min(GAINS[g.ceiling]);
        }
        (g, dev, lowest)
    }

    /// A transmitter switched over (off for 6 s) while the gain was right: a
    /// sweep in the gap must not leave the gain at a level where it came back
    /// (measured: 22.9 dB -> 0.0 dB by a sweep at SNR 2.2 dB).
    #[test]
    fn a_transmitter_off_for_a_moment_does_not_take_the_gain_down() {
        // the 8 bits' noise below, 21 dB from 20 dB of gain, the level allowing up to 29.7 dB
        let curve = |db: f32| (2.5 + db).min(21.0);
        let (g, _, lowest) = run_at(22.9, 16, 120, |k, db| match k {
            // off from 20 s to 26 s, then 2 s back at 2 dB on the way to sync
            80..104 => (false, 0.0),
            104..112 => (true, 2.2),
            _ => (true, curve(db)),
        });
        assert!(lowest >= 20.0, "the ceiling went down to {lowest:.1} dB");
        assert!(GAINS[g.ceiling] >= 20.0, "ceiling {:.1} dB", GAINS[g.ceiling]);
    }

    /// Noise at every gain for 20 s, a few times (an interferer near the
    /// antenna; a log from the UK, 09.12): the sweeps in it must not leave
    /// the gain far down, where the reception is worse once the noise is gone.
    #[test]
    fn noise_at_every_gain_for_a_while_does_not_take_the_gain_down() {
        // 18 dB at the learned 16.6 dB and up; while the noise lasts, a little
        // better at low gains (the interferer overloads less), synchronised,
        // the audio gone
        let curve = |db: f32| (6.0 + db).min(18.0);
        let noisy = |db: f32| if db < 8.0 { 9.0 } else { -3.5 };
        let mut g = GainSeeker::new();
        g.learn_db("5D", 16.6);
        let start = g.retune("5D", &GAINS).unwrap();
        let mut dev = Device { gain: start, ceiling: start, limit: 16, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        let mut low_for = 0;
        for k in 0..240 * 4u64 {
            let noise = matches!(k, 80..160 | 400..460 | 720..800);
            let db = GAINS[dev.gain];
            let snr = if noise { noisy(db) } else { curve(db) };
            let r =
                Report { synced: true, snr, null_snr: snr, ber: 0.0, gain: Some(dev.gain), room: dev.room(), audio: !noise, fibs: k * 10 };
            if let Some(c) = g.on_signal(r, t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            dev.agc();
            // (a quarter of a second each: the time spent far down without the noise)
            if !noise && GAINS[g.ceiling] < 10.0 {
                low_for += 1;
            }
        }
        assert!(low_for <= 40, "{} s far down after the noise", low_for / 4);
        assert!(GAINS[g.ceiling] >= 12.0, "ceiling {:.1} dB", GAINS[g.ceiling]);
    }

    /// Poor reception at a gain far below what the level allows (left there by
    /// an old sweep): most of the room at once, within seconds, not a climb of
    /// probes a dB or two each.
    #[test]
    fn poor_reception_far_below_the_level_rises_at_once() {
        let curve = |db: f32| (2.5 + 3.0 * db).min(21.0);
        // (measured, the climb of a step every half second, measured again)
        let (g, dev, _) = run_at(2.7, 16, 20, |_, db| (true, curve(db)));
        assert!(GAINS[g.ceiling] >= 15.0, "ceiling {:.1} dB", GAINS[g.ceiling]);
        assert_eq!(dev.over, 0, "the gain went above what the level allows");
    }

    #[test]
    fn a_ceiling_far_below_what_the_level_allows_goes_back_up() {
        // measured: 0 dB learned for a multiplex whose level allows 16.6 dB
        // (index 10), 17.5 dB of SNR there for the 8 bits, 37 dB with the gain
        let curve = |db: f32| (17.5 + db * 1.2).min(37.0);
        let (g, dev) = run_learned(curve, 0.0, 10, 120, 0);
        assert!((8.0..=16.6).contains(&GAINS[g.ceiling]), "ceiling {:.1} dB", GAINS[g.ceiling]);
        assert_eq!(dev.gain, g.ceiling);
        assert_eq!(dev.over, 0, "the gain went above what the level allows");
        // the climb, a step at a time, kept after tuning again
        assert!(dev.changes <= g.ceiling as u32, "{} gain changes", dev.changes);
        assert_eq!(g.learned.get("5B"), Some(&GAINS[g.ceiling]));
    }

    #[test]
    fn a_rise_waits_for_the_demodulator_upset_by_the_step() {
        let curve = |db: f32| (17.5 + db * 1.2).min(37.0);
        let (g, dev) = run_learned(curve, 0.0, 10, 120, 3);
        assert!(GAINS[g.ceiling] >= 8.0, "ceiling {:.1} dB", GAINS[g.ceiling]);
        assert!(dev.changes <= g.ceiling as u32, "{} gain changes", dev.changes);
    }

    #[test]
    fn a_rise_that_is_no_better_is_not_tried_again() {
        // the SNR is the signal's own: more gain wins nothing (the probes of a
        // few dB stay; a rise goes most of the 16.6 dB of room)
        let mut g = GainSeeker::new();
        g.learn_db("5B", 0.0);
        let start = g.retune("5B", &GAINS).unwrap();
        let mut dev = Device { gain: start, ceiling: start, limit: 10, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        let mut rises = 0;
        for k in 0..1200 * 4 {
            if k == 600 * 4 {
                let c = g.retune("5B", &GAINS).unwrap();
                dev.apply(Ceiling { index: c, jump: true });
            }
            let rising = g.rising;
            if let Some(c) = g.on_signal(report(true, 20.0, 20.0, Some(dev.gain), dev.room()), t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            if g.rising && !rising {
                rises += 1;
            }
            dev.agc();
        }
        assert_eq!(GAINS[g.ceiling], 0.0);
        // once: not again after 4 minutes, nor after tuning again
        assert_eq!(rises, 1, "{rises} rises");
    }

    #[test]
    fn a_rise_that_loses_the_signal_goes_back() {
        // more gain overloads the tuner: nothing received above 5 dB
        let mut g = GainSeeker::new();
        g.learn_db("5B", 0.0);
        let start = g.retune("5B", &GAINS).unwrap();
        let mut dev = Device { gain: start, ceiling: start, limit: 10, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        for k in 0..60 * 4 {
            let seen = if GAINS[dev.gain] > 5.0 { (false, 0.0, -10.0) } else { (true, 20.0, 20.0) };
            if let Some(c) = g.on_signal(report(seen.0, seen.1, seen.2, Some(dev.gain), dev.room()), t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            dev.agc();
        }
        assert_eq!(dev.gain, 0);
        assert_eq!(GAINS[g.ceiling], 0.0);
        // the climb up to where the level stops it, and back at once
        assert!(dev.changes <= 12, "{} gain changes", dev.changes);
        assert!(g.no_rise.contains_key("5B"), "not blocked");
    }

    /// A channel on a device allowing gains up to `limit`, from a ceiling
    /// learned before (else the default): the SNR and the bit error ratio of
    /// the FIC by the gain. With the gain changes of the last five minutes.
    fn run_quality(quality: impl Fn(f32) -> (f32, f32), learned: Option<f32>, limit: usize, seconds: u64) -> (GainSeeker, Device, u32) {
        let mut g = GainSeeker::new();
        if let Some(db) = learned {
            g.learn_db("11B", db);
        }
        let start = g.retune("11B", &GAINS).unwrap();
        let mut dev = Device { gain: start, ceiling: start, limit, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        let mut before = 0;
        for k in 0..seconds * 4 {
            if k == seconds.saturating_sub(300) * 4 {
                before = dev.changes;
            }
            let (snr, ber) = quality(GAINS[dev.gain]);
            let r = Report { synced: true, snr, null_snr: snr, ber, gain: Some(dev.gain), room: dev.room(), audio: true, fibs: 0 };
            if let Some(c) = g.on_signal(r, t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            dev.agc();
        }
        let late = dev.changes - before;
        (g, dev, late)
    }

    #[test]
    fn a_gain_is_better_by_the_bit_errors_where_they_can_be_counted() {
        let q = |snr: f32, ber: f32| Quality { snr, ber };
        // no errors to count: the SNR
        assert!(q(12.6, 0.0).better_than(&q(12.0, 2e-4)));
        assert!(!q(12.3, 0.0).better_than(&q(12.0, 0.0)));
        // errors to count: they decide, whatever the SNR
        assert!(q(10.0, 3e-2).better_than(&q(11.0, 6e-2)));
        assert!(!q(14.0, 6e-2).better_than(&q(10.0, 6e-2)));
        assert!(!q(30.0, 5e-3).better_than(&q(17.0, 0.0)));
        assert!(q(17.0, 0.0).better_than(&q(30.0, 5e-3)));
        // not by what a steady signal differs between two measurements
        assert!(!q(10.0, 5e-2).better_than(&q(10.0, 6e-2)));
        assert!(q(31.0, 5e-3).good() && !q(31.0, 2e-2).good() && !q(29.0, 0.0).good());
    }

    /// Where neither gain brings anything out of the decoder its bit errors
    /// say nothing: the SNR does.
    #[test]
    fn too_many_bit_errors_leave_it_to_the_snr() {
        let q = |snr: f32, ber: f32| Quality { snr, ber };
        assert!(q(2.8, 0.14).better_than(&q(-9.1, 0.11)));
        assert!(!q(-9.1, 0.11).better_than(&q(2.8, 0.14)));
        assert!(q(6.0, 0.096).better_than(&q(-5.0, 0.11)));
        // (one that decodes well enough to count is better by its errors)
        assert!(q(5.0, 0.04).better_than(&q(5.0, 0.12)));
        assert!(!q(12.0, 0.12).better_than(&q(5.0, 0.04)));
    }

    #[test]
    fn bit_errors_decide_between_gains_of_the_same_snr() {
        // a tuner driven too hard by what it receives: the SNR (against the
        // null symbol) is the same at every gain, the errors come with the gain
        let (g, _, _) = run_quality(|db| (12.0, 2e-3 * 10f32.powf((db - 20.0) / 10.0)), None, GAINS.len() - 1, 600);
        assert!(GAINS[g.ceiling] <= 20.7, "ceiling {:.1} dB", GAINS[g.ceiling]);
    }

    #[test]
    fn a_good_snr_with_many_bit_errors_is_not_left_alone() {
        let (g, _, late) = run_quality(|db| (32.0, 3e-2 * 10f32.powf((db - 40.2) / 10.0)), None, GAINS.len() - 1, 900);
        assert!(GAINS[g.ceiling] < 34.0, "ceiling {:.1} dB", GAINS[g.ceiling]);
        // (and once the errors are few it is)
        assert_eq!(late, 0, "{late} gain changes in the last five minutes");
    }

    #[test]
    fn a_rise_that_brings_bit_errors_goes_back() {
        // more SNR with the gain, and errors that were not there
        let quality = |db: f32| ((17.5 + db * 1.2).min(37.0), if db > 5.0 { 5e-3 } else { 0.0 });
        let (g, dev, _) = run_quality(quality, Some(0.0), 10, 600);
        // (up by probes as far as no errors come: more SNR there)
        assert!(GAINS[g.ceiling] <= 5.0, "ceiling {:.1} dB", GAINS[g.ceiling]);
        assert_eq!(dev.gain, g.ceiling);
    }

    #[test]
    fn a_few_bit_errors_at_a_good_snr_are_left_alone() {
        let (_, dev, _) = run_quality(|_| (31.0, 5e-3), Some(25.4), 14, 600);
        assert_eq!(dev.changes, 0);
    }

    #[test]
    fn room_is_left_unused_where_nothing_is_to_win() {
        // an SNR nobody hears the difference of
        let (_, dev) = run_learned(|_| 31.0, 0.0, 10, 600, 0);
        assert_eq!(dev.changes, 0);
        // little room: the gain is about where the AGC would have it (probes, no rise)
        let (g, _) = run_learned(|_| 20.0, 8.7, 10, 600, 0);
        assert!(!g.no_rise.contains_key("5B"), "a rise was tried");
        assert_eq!(GAINS[g.ceiling], 8.7);
    }

    #[test]
    fn a_probe_takes_the_smaller_of_two_steps_as_far_from_three_db() {
        let mut g = GainSeeker::new();
        g.retune("11A", &GAINS);
        g.ceiling = 6;
        assert_eq!(GAINS[g.step(-1).unwrap()], 7.7);
        assert_eq!(GAINS[g.step(1).unwrap()], 12.5);
    }

    #[test]
    fn a_strong_signal_brings_the_ceiling_down_to_the_gain_used() {
        // a strong multiplex: the signal level allows the AGC 8.7 dB (index 6), the
        // SNR is worse above it; the probes up must not throw the gain there
        let curve = |db: f32| Some(if db <= 8.7 { 19.5 } else { 19.5 - (db - 8.7) * 0.35 });
        let (g, dev) = run_device(curve, "11A", 600, 6);
        assert!(g.ceiling <= 6, "ceiling {:.1} dB", GAINS[g.ceiling]);
        assert_eq!(dev.over, 0, "the gain went above what the level allows");
        // the walk down from the 40 dB of the start, then a few probes down
        assert!(dev.changes <= 30, "{} gain changes in ten minutes", dev.changes);
    }

    /// A weak multiplex synchronised at the gain learned, its audio 8 s after
    /// tuning (measured: an SNR of -6.8 dB 3 s after tuning, about 2 dB
    /// later): the gain is left alone until then, and not swept after.
    #[test]
    fn a_weak_signal_keeps_its_gain_until_its_audio_comes() {
        let mut g = GainSeeker::new();
        g.learn_db("12D", 14.4);
        let start = g.retune("12D", &GAINS).unwrap();
        let mut dev = Device { gain: start, ceiling: start, limit: GAINS.len() - 1, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        let mut first_change = None;
        for k in 0..60 * 4 {
            let snr = if k < 12 { -6.8 } else { 2.0 };
            let r =
                Report { synced: true, snr, null_snr: snr, ber: 0.1, gain: Some(dev.gain), room: dev.room(), audio: k >= 32, fibs: 2 * k };
            if let Some(c) = g.on_signal(r, t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            if dev.changes > 0 && first_change.is_none() {
                first_change = Some(k);
            }
            dev.agc();
        }
        // (the audio at 8 s, then 1.5 s to settle and 3 s of measuring before a probe)
        assert!(first_change.is_none_or(|k| k >= 48), "the gain changed {:.2} s after tuning", first_change.unwrap() as f32 / 4.0);
        assert!(!g.swept, "swept");
        assert_eq!(GAINS[g.ceiling], 14.4);
    }

    /// Without audio, a synchronised weak signal whose FIC comes through is
    /// measured once `ACQUIRE` is over (a channel nobody listens to); one whose
    /// FIC does not come through at once.
    #[test]
    fn a_weak_signal_without_audio_is_swept_after_the_acquisition() {
        let first = |fibs: fn(u64) -> u64| {
            let mut g = GainSeeker::new();
            let start = g.retune("12D", &GAINS).unwrap();
            let t0 = Instant::now();
            for k in 0..40 * 4 {
                let r =
                    Report { synced: true, snr: 2.0, null_snr: 2.0, ber: 0.1, gain: Some(start), room: None, audio: false, fibs: fibs(k) };
                if g.on_signal(r, t0 + Duration::from_millis(250 * k)).is_some() {
                    return Some(k);
                }
            }
            None
        };
        // (10 s, then 2.5 s of poor reception)
        let k = first(|k| 2 * k).expect("never swept");
        assert!((40..=52).contains(&k), "swept {:.2} s after tuning", k as f32 / 4.0);
        let k = first(|_| 0).expect("never swept");
        assert!((12..=14).contains(&k), "swept {:.2} s after tuning", k as f32 / 4.0);
    }

    /// A multiplex at an SNR of 1 dB at every gain, its audio breaking off for 6 s of
    /// every 16 (measured: swept every 30 s): sweeps that keep the gain come
    /// less and less often.
    #[test]
    fn sweeps_that_keep_the_gain_come_less_often() {
        let mut g = GainSeeker::new();
        let start = g.retune("9C", &GAINS).unwrap();
        let mut dev = Device { gain: start, ceiling: start, limit: GAINS.len() - 1, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        let (mut sweeps, mut sweeping) = (0, false);
        for k in 0..600 * 4 {
            let audio = k % 64 < 40;
            let r = Report { synced: true, snr: 1.0, null_snr: 1.0, ber: 0.17, gain: Some(dev.gain), room: dev.room(), audio, fibs: 3 * k };
            if let Some(c) = g.on_signal(r, t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            if g.sweep.is_some() && !sweeping {
                sweeps += 1;
            }
            sweeping = g.sweep.is_some();
            dev.agc();
        }
        assert!(sweeps <= 5, "{sweeps} sweeps in ten minutes");
    }

    #[test]
    fn sweeps_that_find_nothing_come_less_often() {
        let mut g = GainSeeker::new();
        g.learn_db("11D", 48.0);
        let start = g.retune("11D", &GAINS).unwrap();
        let mut ceiling = start;
        let t0 = Instant::now();
        let (mut sweeps, mut sweeping) = (0, false);
        for k in 0..600 * 4 {
            if let Some(c) = g.on_signal(report(false, 0.0, -10.0, Some(ceiling), None), t0 + Duration::from_millis(250 * k)) {
                ceiling = c.index;
            }
            if g.sweep.is_some() && !sweeping {
                sweeps += 1;
            }
            sweeping = g.sweep.is_some();
        }
        assert_eq!(ceiling, start);
        // at 4 s, 64 s, 184 s and 424 s (every 30 s before: 20 sweeps)
        assert_eq!(sweeps, 4, "{sweeps} sweeps in ten minutes");
    }

    /// The same SNR at every gain, fading in and out by 3 dB over two minutes:
    /// a probe measured while the signal grows looks better, the ceiling measured
    /// again after it shows why.
    #[test]
    fn a_probe_that_only_looked_better_is_not_taken() {
        let mut g = GainSeeker::new();
        g.learn_db("5D", 25.4);
        let start = g.retune("5D", &GAINS).unwrap();
        // (the level allows 33.8 dB: no rise)
        let mut dev = Device { gain: start, ceiling: start, limit: 18, ticks: 0, changes: 0, over: 0 };
        let t0 = Instant::now();
        let mut moves = 0;
        let mut ceiling = g.ceiling;
        for k in 0..1200 * 4 {
            let snr = 6.0 + 3.0 * (k as f32 * 0.25 * std::f32::consts::TAU / 120.0).sin();
            if let Some(c) = g.on_signal(report(true, snr, snr, Some(dev.gain), dev.room()), t0 + Duration::from_millis(250 * k)) {
                dev.apply(c);
            }
            if g.ceiling != ceiling {
                moves += 1;
                ceiling = g.ceiling;
            }
            dev.agc();
        }
        assert_eq!(moves, 0, "the ceiling moved {moves} times, to {:.1} dB", GAINS[g.ceiling]);
    }
}
