//! Transmitter Identification Information decoding from the null symbol
//! (EN 300 401 clause 14.8, transmission mode I).
//!
//! The TII signal consists of carrier pairs; both carriers of a pair carry the
//! same phase, so X[k] * conj(X[k+1]) accumulates coherently while noise does
//! not. The four 384 carrier blocks repeat the same comb/pattern and are summed.
//! Results are integrated over several frames before detection.
//!
//! Transmitters send TII in every other null symbol: the sums are kept by
//! parity, the products come from the parity with the codes, the noise (and
//! anything that is there in both, a spur or a carrier) from the other.
//! Results come every `integration` frames (1.5 s) from the last `window`
//! frames (25 s): a weak code needs the long sum, a scan the early results.
//! Each result has two passes: codes of any pattern at the full thresholds,
//! then, on the other combs, the patterns already found at lower ones (the
//! transmitters of one network mostly share a pattern).
//!
//! Each null symbol is weighed by its noise (one noisier than usual counts
//! less), one with a burst of power is left out, and a code's groups must
//! agree in phase, as a transmitter's do.
//!
//! Some transmitters give the second carrier of a pair the phase of the phase
//! reference symbol on that carrier instead of the first one's: their products
//! turn by 0, 90 or 180 degrees from block to block and cancel in the sum
//! (a recording with eight or more transmitters: none found, each block alone
//! 10 to 12 dB over the noise). The products are summed both ways, and each
//! comb takes the way it comes out stronger.

use crate::consts::{prs_phase_quadrant, T_U};
use crate::tiimix::TiiMix;
use num_complex::Complex32;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub const PAIRS: usize = 192;

/// Frames left out after a retune or a loss of synchronisation. The frequency
/// tracking takes 0.4 of the error per frame, so a fractional offset of half a
/// carrier needs about ten frames to come under 3 Hz; before that each carrier
/// leaks into its neighbours, and a strong transmitter came out with the codes
/// of the combs beside its own (up to four on each side, 17 to 30 dB lower,
/// only in the first result after tuning; a recording moved by 3.4 kHz shows
/// it too).
pub const SETTLE_FRAMES: usize = 10;

/// 8 bit pattern (b0 = MSB) of TII main identifier 0..69.
pub fn tii_pattern(main: u8) -> u8 {
    let mut n = 0;
    for v in 0u16..256 {
        if v.count_ones() == 4 {
            if n == main {
                return v as u8;
            }
            n += 1;
        }
    }
    0
}

fn pattern_to_main(p: u8) -> Option<u8> {
    let mut n = 0;
    for v in 0u16..256 {
        if v.count_ones() == 4 {
            if v as u8 == p {
                return Some(n);
            }
            n += 1;
        }
    }
    None
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TiiCode {
    pub main: u8,
    pub sub: u8,
    /// Level relative to the strongest transmitter in dB (0 = strongest).
    pub level_db: f32,
    /// Absolute detection metric (for debugging / sorting).
    pub strength: f32,
    /// Ratio of the weakest pattern carrier over the noise level in dB.
    pub margin_db: f32,
    /// The transmitter's own SNR in dB, from its TII carriers: their power over
    /// the mean power of the null symbol, the scale of the multiplex SNR (which
    /// adds up all transmitters of a single frequency network, also those that
    /// send no TII). None where it was not measured (older DX recordings).
    pub snr_db: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TiiMode {
    Sensitive,
    Reliable,
}

/// The sums of the null symbols of one parity: transmitters send TII in every
/// other null symbol (EN 300 401 14.8; measured 2026-12-15 on three networks:
/// a code's carriers 22-23 dB over the noise in one parity, at the noise in the
/// other), so the frames of one parity hold the codes and those of the other
/// the noise and the interferers alone, on the very same carriers.
#[derive(Clone)]
struct Half {
    acc: Vec<Complex32>,
    acc_own: Vec<Complex32>,
    /// The carriers of the next pair against those of each: first against
    /// second, second against second, first against first (`drop_spilt`).
    beside: Vec<[Complex32; 3]>,
    /// Power of the first and of the second carrier of each pair (the four blocks).
    first: Vec<f64>,
    second: Vec<f64>,
    frames: usize,
}

impl Half {
    fn new() -> Self {
        let zero = Complex32::new(0.0, 0.0);
        Half {
            acc: vec![zero; 4 * PAIRS],
            acc_own: vec![zero; 4 * PAIRS],
            beside: vec![[zero; 3]; 4 * PAIRS],
            first: vec![0.0; PAIRS],
            second: vec![0.0; PAIRS],
            frames: 0,
        }
    }

    fn add(&mut self, o: &Half) {
        self.acc.iter_mut().zip(&o.acc).for_each(|(a, b)| *a += b);
        self.acc_own.iter_mut().zip(&o.acc_own).for_each(|(a, b)| *a += b);
        self.beside.iter_mut().flatten().zip(o.beside.iter().flatten()).for_each(|(a, b)| *a += b);
        self.first.iter_mut().zip(&o.first).for_each(|(a, b)| *a += b);
        self.second.iter_mut().zip(&o.second).for_each(|(a, b)| *a += b);
        self.frames += o.frames;
    }

    /// The power of the block-summed pair products per frame, the stronger
    /// way: the parity with the codes has theirs on top of the noise. Not the
    /// carriers' power: that followed the noise (a noisier stretch with one
    /// frame more of one parity took the one without codes), and a weak code
    /// adds to it next to nothing (with the noise weighing, the parities came
    /// out alike at a multiplex SNR of 1 dB).
    fn coherent(&self) -> f64 {
        let e = |acc: &[Complex32]| block_sums(acc).iter().map(|c| c.norm_sqr() as f64).sum::<f64>();
        e(&self.acc).max(e(&self.acc_own)) / self.frames.max(1) as f64
    }
}

/// The sums of one stretch of `integration` frames (see `TiiDecoder`), by parity.
struct Stretch {
    halves: [Half; 2],
}

/// What the codes are found in, from the sums of a window by parity.
struct Window {
    frames: usize,
    /// Block-summed pair magnitudes, both ways, what the frames without codes
    /// hold well over their noise taken off.
    mags: Vec<f32>,
    mags_own: Vec<f32>,
    /// The block-summed pair products (`coherence`).
    pc: Vec<Complex32>,
    pc_own: Vec<Complex32>,
    /// Whether every comb has a background (`POWER_BACKGROUND`): of the pair
    /// products as they came, not without what they have in common.
    background: bool,
    background_own: bool,
    beside: Vec<[Complex32; 3]>,
    /// The magnitude of each block (block * PAIRS + pair).
    blocks: Vec<f32>,
    blocks_own: Vec<f32>,
    /// Median pair magnitude of the frames without codes.
    noise: f32,
    noise_own: f32,
    /// Carrier powers of the code frames less those of the others, per frame,
    /// and the noise of that (`occupancy_fits`).
    sym: Vec<(f32, f32)>,
    spread: f32,
    /// Power per carrier of each pair, averaged over the blocks and frames.
    carriers: Vec<f32>,
}

impl Window {
    /// `turn`: the phase of a pair's second carrier as its own (`TiiDecoder::turn`).
    fn of(on: &Half, off: &Half, turn: &[Complex32]) -> Self {
        let frames = on.frames;
        let own = |acc: &[Complex32]| -> Vec<Complex32> { acc.iter().zip(turn).map(|(a, t)| a * t).collect() };
        // (what all pairs have in common off each, by block)
        let (common_on, common_off) = (common(&on.acc), common(&off.acc));
        let less = |acc: &[Complex32], common: &[Complex32; 4]| -> Vec<Complex32> {
            acc.iter().enumerate().map(|(i, c)| c - common[i / PAIRS]).collect()
        };
        let (on_acc, off_acc) = (less(&on.acc, &common_on), less(&off.acc, &common_off));
        // (that of a strong transmitter is the same with and without codes, that of clicks is not)
        let (a, b): (Complex32, Complex32) = (common_on.iter().sum(), common_off.iter().sum());
        let lasting = (a - b).norm() < BACKGROUND_ALIKE * a.norm();
        let (on_own, off_own) = (own(&on_acc), own(&off_acc));
        // magnitude rather than the real part: the absolute phase of a pair depends
        // on the FFT window position inside the null symbol
        let summed = |acc: &[Complex32]| -> Vec<f32> { block_sums(acc).iter().map(|c| c.norm()).collect() };
        let median = |v: &[f32]| -> f32 {
            let mut s = v.to_vec();
            s.sort_by(|a, b| a.total_cmp(b));
            s[PAIRS / 2].max(1e-12)
        };
        let (mut mags, mut mags_own) = (summed(&on_acc), summed(&on_own));
        // noise from the frames without codes (no code lifts their median), and
        // what those frames hold well over it (spurs, a carrier of analogue TV)
        // taken off: only the excess, the noise of a pair stays as it is
        let (m, mo) = (summed(&off_acc), summed(&off_own));
        let (noise, noise_own) = (median(&m), median(&mo));
        let take = |v: &mut [f32], off: &[f32], noise: f32| {
            v.iter_mut().zip(off).for_each(|(a, b)| *a = (*a - (b - EXCESS * noise).max(0.0)).max(0.0))
        };
        take(&mut mags, &m, noise);
        take(&mut mags_own, &mo, noise_own);
        let per = |v: f64, h: &Half| v / h.frames.max(1) as f64;
        let sym: Vec<(f32, f32)> = (0..PAIRS)
            .map(|i| ((per(on.first[i], on) - per(off.first[i], off)) as f32, (per(on.second[i], on) - per(off.second[i], off)) as f32))
            .collect();
        // (the noise of a pair's power excess: most pairs carry none, the median
        // deviation of all of them)
        let (mid, spread) = {
            let mut e: Vec<f32> = sym.iter().map(|(a, b)| a + b).collect();
            e.sort_by(|a, b| a.total_cmp(b));
            let mid = e[PAIRS / 2];
            let mut dev: Vec<f32> = e.iter().map(|v| (v - mid).abs()).collect();
            dev.sort_by(|a, b| a.total_cmp(b));
            (mid, 1.4826 * dev[PAIRS / 2])
        };
        // (a frame is weighed by its median carrier, which the codes lift: the
        // noise of the code frames comes out lower than that of the others)
        // (and where the empty frames hold a spur the power scatters with it: less for as much)
        let empty: Vec<f64> = (0..PAIRS).map(|i| off.first[i] + off.second[i]).collect();
        let usual = {
            let mut s = empty.clone();
            s.sort_by(|a, b| a.total_cmp(b));
            s[PAIRS / 2].max(1e-30)
        };
        let sym: Vec<(f32, f32)> = sym
            .iter()
            .zip(&empty)
            .map(|((a, b), e)| (a - mid / 2.0, b - mid / 2.0, (e / usual).max(1.0) as f32))
            .map(|(a, b, over)| (a / over, b / over))
            .collect();
        let n = (8 * frames.max(1)) as f64;
        Window {
            frames,
            mags,
            mags_own,
            pc: block_sums(&on_acc),
            pc_own: block_sums(&on_own),
            background: lasting && comb_background(&block_sums(&on.acc)) >= POWER_BACKGROUND,
            background_own: lasting && comb_background(&block_sums(&on.acc_own)) >= POWER_BACKGROUND,
            beside: on.beside.clone(),
            blocks: on_acc.iter().map(|c| c.norm()).collect(),
            blocks_own: on_own.iter().map(|c| c.norm()).collect(),
            noise,
            noise_own,
            sym,
            spread,
            carriers: on.first.iter().zip(&on.second).map(|(a, b)| ((a + b) / n) as f32).collect(),
        }
    }
}

/// The long window is this many windows (about 100 s): a code 24 dB under the
/// local one has its groups 1.4 to 2.8 times the noise in one window, 3 to 5.6
/// in four. Only on the combs still free, after the window's own codes; a
/// scan never stays that long.
const LONG: usize = 4;
/// Stretches kept at most (about 30 kB each): with fewer frames between
/// results than 16 the long window is shorter, or none.
const LONG_STRETCHES: usize = 64;

/// A gain change of the receiver (a gain search after tuning, its AGC moving
/// far): a step inside a null symbol smears its carriers into others, and the
/// long window kept the codes of no transmitter so made for many results (on
/// air 2026-12-16: one 9 s after a retune, during the gain search). The server
/// tells (RxCommand::TiiGainChanged, steps of 3 dB or more): the window starts
/// again. Frames left out after a gain change.
const GAIN_SETTLE: usize = 4;

/// A null symbol with over this many times the usual power of its parity on
/// the pair carriers stays out of the sums: a burst of interference, or a
/// moment of the receiver, on part of the band (the weighing by the noise does
/// not see one under half of the carriers). On air (2026-12-16) one moment
/// gave seven codes of no transmitter 16 to 19 dB under the local one for
/// exactly a window (24.6 s), five of them confirmed. Recordings (18, two of
/// them in a car) have frames up to 3 times their parity's usual power in
/// passing (fading, interference coming and going): a threshold of 2 lost
/// real codes there. A power that stays up becomes the usual one after half
/// of `RECENT` frames.
const BURST: f64 = 4.0;
/// Frames of each parity whose medians are the usual power and noise.
const RECENT: usize = 32;
/// Fewer frames of a parity than this since a restart: no usual power yet.
const RECENT_MIN: usize = 8;

/// The median of the last frames, once there are `RECENT_MIN` of them.
fn usual(v: &VecDeque<f64>) -> Option<f64> {
    (v.len() >= RECENT_MIN).then(|| {
        let mut s: Vec<f64> = v.iter().copied().collect();
        s.sort_by(|a, b| a.total_cmp(b));
        s[s.len() / 2]
    })
}

fn remember(v: &mut VecDeque<f64>, x: f64) {
    v.push_back(x);
    if v.len() > RECENT {
        v.pop_front();
    }
}

/// The pair products of one transmitter have one phase in all its groups
/// (that of the delay between neighbouring carriers, 1 kHz apart), those of
/// noise have any: a code's groups summed come within this of their
/// magnitudes summed. Measured (2026-12-16, 18 recordings and the polygon):
/// codes of the transmitter list 1.00 in the median, 0.93 at the first
/// percentile of the weak ones (under -20 dB); patterns of noise over 0.8 in
/// 19 %.
const COHERENCE: f32 = 0.8;

/// What the pair products of each block have in common: energy at one moment
/// of the null symbol (a click, the end of the data symbol before it, by
/// echoes) gives all of them one phase, at any level. Most pairs carry no code,
/// the median of them (of both parts) is it.
fn common(acc: &[Complex32]) -> [Complex32; 4] {
    let median = |mut v: Vec<f32>| {
        let mid = v.len() / 2;
        *v.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1
    };
    [0, 1, 2, 3].map(|j| {
        let block = &acc[j * PAIRS..(j + 1) * PAIRS];
        Complex32::new(median(block.iter().map(|c| c.re).collect()), median(block.iter().map(|c| c.im).collect()))
    })
}

/// Pair products summed over the four blocks (block * PAIRS + pair -> pair).
fn block_sums(acc: &[Complex32]) -> Vec<Complex32> {
    (0..PAIRS).map(|i| (0..4).map(|j| acc[j * PAIRS + i]).sum()).collect()
}

/// How alike the phases of a code's groups are: the block-summed pair
/// products of the groups summed, over the sum of their magnitudes.
fn coherence(pairs: &[Complex32], comb: usize, groups: &[usize]) -> f32 {
    let sum: Complex32 = groups.iter().map(|&b| pairs[comb + 24 * b]).sum();
    let den: f32 = groups.iter().map(|&b| pairs[comb + 24 * b].norm()).sum();
    sum.norm() / den.max(1e-30)
}

/// The low tier of the sensitive mode: a code under the full thresholds
/// counts when its four groups stand out of their comb, are in one phase and
/// each carries power of its own. Codes 36 to 44 dB under a local transmitter
/// (a recording of 16 bits, 2026-12-17) had their groups 1.0 to 2.6 times the
/// noise, 0.98 to 1.00 in phase: under the full thresholds, though plain to
/// see. Any pattern: the fourth group over the noise and over the fifth.
const LOW_RATIO: f32 = 1.5;
const LOW_GAP: f32 = 2.0;
/// A pattern found already (at the full thresholds): its weakest group over
/// the noise and over the strongest of the other four.
const LOW_KNOWN_RATIO: f32 = 0.8;
const LOW_KNOWN_GAP: f32 = 1.5;
/// The phases of the groups alike (see `coherence`).
const LOW_COHERENCE: f32 = 0.97;
/// The power of each group in the code frames less that of the others, in
/// its spread over the pairs (`Window::spread`). The phase alone let noise
/// through: about one code of no transmitter in some hours of a multiplex.
/// Measured (2026-12-17, 49 recordings and 47 synthetic networks with
/// noise, echoes, an image, a clipping or coarse 8-bit converter, frequency
/// and gain steps, phase noise, bursts): the candidates of noise that passed
/// the rest had it -2.8 in the median and at most 0.46, the codes sent 1 to 6.
const LOW_POWER: f32 = 1.0;

/// The power tier of the sensitive mode: the four groups with the most power
/// of their own (code frames less the others, in the spread), the weakest at
/// least `POWER_TIER`, the other four at most `POWER_OTHER` of it. Next to a
/// local transmitter 40 dB stronger every comb carries a background in its
/// pair products, all groups in one phase, as strong as a code 44 dB under the
/// local one: ranked by magnitude the background's groups win, and on a
/// multiplex without TII any four of them are in one phase. So the comb's
/// background (the mean pair product of its other four groups) is taken off
/// first; what is left of the four must be in one phase (`POWER_COHERENCE`)
/// and each at least `POWER_RESIDUAL` times the noise. Measured (2026-12-18,
/// a recording of 16 bits next to a local transmitter): a code 44.6 dB under
/// it had its groups at 0.5 to 1.1 times the noise, their power of their own
/// 2.95 in the median and the other groups' at most 0.54; 49 recordings and
/// 47 synthetic networks gave no code that was not sent.
const POWER_TIER: f32 = 1.0;
const POWER_OTHER: f32 = 0.5;
const POWER_COHERENCE: f32 = 0.97;
const POWER_RESIDUAL: f32 = 1.0;

/// The power tier takes a comb background off, so it runs only where there
/// is one: in the median comb the eight groups at least this much in one
/// phase (`coherence`). Next to a transmitter 40 dB over the noise that is
/// 0.97 to 0.99; with no such transmitter it stays under 0.7, and there the
/// tier took noise for codes (among them copies of the strong code on other
/// combs, in its pattern).
const POWER_BACKGROUND: f32 = 0.9;
/// ... and it is the same in the frames without codes, but for this part of it.
const BACKGROUND_ALIKE: f32 = 0.3;

/// The coherence of all eight groups in the median comb: near 1 where a
/// strong transmitter puts a background in one phase into every comb.
fn comb_background(pc: &[Complex32]) -> f32 {
    let all: Vec<usize> = (0..8).collect();
    let mut c: Vec<f32> = (0..24).map(|comb| coherence(pc, comb, &all)).collect();
    c.sort_by(|a, b| a.total_cmp(b));
    c[12]
}

/// The groups of `comb` the power tier takes (see `POWER_TIER`), if any.
fn power_tier(pc: &[Complex32], sym: &[(f32, f32)], spread: f32, noise: f32, comb: usize) -> Option<Vec<usize>> {
    if spread <= 0.0 {
        return None;
    }
    let e = |b: usize| (sym[comb + 24 * b].0 + sym[comb + 24 * b].1) / spread;
    let mut ord: Vec<usize> = (0..8).collect();
    ord.sort_by(|&a, &b| e(b).total_cmp(&e(a)));
    let weakest = ord[..4].iter().map(|&b| e(b)).fold(f32::MAX, f32::min);
    let other = ord[4..].iter().map(|&b| e(b)).fold(f32::MIN, f32::max);
    if weakest < POWER_TIER || other > POWER_OTHER * weakest {
        return None;
    }
    let background: Complex32 = ord[4..].iter().map(|&b| pc[comb + 24 * b]).sum::<Complex32>() / 4.0;
    let left: Vec<Complex32> = ord[..4].iter().map(|&b| pc[comb + 24 * b] - background).collect();
    let together = left.iter().sum::<Complex32>().norm() / left.iter().map(|z| z.norm()).sum::<f32>().max(1e-30);
    let least = left.iter().map(|z| z.norm()).fold(f32::MAX, f32::min);
    let most = left.iter().map(|z| z.norm()).fold(0.0, f32::max);
    if together < POWER_COHERENCE || least < POWER_RESIDUAL * noise || most > SPREAD * least {
        return None;
    }
    let mut groups = ord[..4].to_vec();
    groups.sort_unstable();
    Some(groups)
}

/// The weakest power of a code's groups (code frames less the others) in its
/// spread over the pairs; 0 without a spread (no low tier then).
fn power_excess(sym: &[(f32, f32)], spread: f32, comb: usize, groups: &[usize]) -> f32 {
    if spread <= 0.0 {
        return 0.0;
    }
    groups.iter().map(|&b| sym[comb + 24 * b].0 + sym[comb + 24 * b].1).fold(f32::MAX, f32::min) / spread
}

/// Every tier asks for power of its own in a code's groups: over the median
/// pair in each of them, `POWER_MEAN` spreads on average (4 sigma of the four).
/// The pair products alone do not tell a code: what they have in common is
/// taken off (`common`), but not all of what an interferer adds. (Not in each
/// group: one of a real code may be near nothing in a fade.)
const POWER_MEAN: f32 = 2.0;

fn has_power(sym: &[(f32, f32)], spread: f32, comb: usize, groups: &[usize]) -> bool {
    if spread <= 0.0 {
        return true;
    }
    let sum: f32 = groups.iter().map(|&b| sym[comb + 24 * b].0 + sym[comb + 24 * b].1).sum();
    power_excess(sym, spread, comb, groups) >= 0.0 && sum >= POWER_MEAN * spread * groups.len() as f32
}

/// The spectrum on the carriers of a sender as they lie in this receiver:
/// carrier k at k (1 + `clock`) + `off` bins. At 60 ppm the outer ones lie 0.046
/// off and leak into those beside them, 27 dB down at one carrier: a strong
/// code came out on the combs beside its own. The bins hold the whole window,
/// so what they are at another place is a sum over those around it (the kernel
/// of the window).
fn on_carriers(fft: &[Complex32], clock: f32, off: f32) -> Vec<Complex32> {
    use std::f32::consts::PI;
    const REACH: usize = 48;
    const WIDTH: usize = 2 * REACH + 1;
    const LANES: usize = 8;
    /// Nearer to its bin a carrier stays as it is (66 dB down at one carrier).
    const ON_BIN: f32 = 5e-4;
    let n = T_U as f32;
    let first = -768 - REACH as i32;
    let part = |f: fn(&Complex32) -> f32| -> Vec<f32> {
        (first..=768 + REACH as i32).map(|k| f(&fft[k.rem_euclid(T_U as i32) as usize])).collect()
    };
    let (re, im) = (part(|v| v.re), part(|v| v.im));
    let mut out = fft.to_vec();
    for k in (-768..=768i32).filter(|&k| k != 0) {
        let d = off + k as f32 * clock;
        if d.abs() < ON_BIN {
            continue;
        }
        // sum over t of e^(2 pi j t (m - d) / N) = sin(pi d) e^(-j pi d) (j - cot x), x = pi (m - d) / N
        let mut cot = [0f32; WIDTH];
        for (i, c) in cot.iter_mut().enumerate() {
            let x = PI * (i as f32 - REACH as f32 - d) / n;
            *c = 1.0 / x - x / 3.0;
        }
        let from = (k - first) as usize - REACH;
        // (sums by lanes: what the compiler turns into vector instructions)
        let sums = |v: &[f32]| -> (f32, f32) {
            let (mut plain, mut turned) = ([0f32; LANES], [0f32; LANES]);
            let (v, w) = (v[from..from + WIDTH].chunks_exact(LANES), cot.chunks_exact(LANES));
            let rest: (f32, f32) = v.remainder().iter().zip(w.remainder()).fold((0.0, 0.0), |s, (a, b)| (s.0 + a, s.1 + a * b));
            for (a, b) in v.zip(w) {
                for l in 0..LANES {
                    plain[l] += a[l];
                    turned[l] += a[l] * b[l];
                }
            }
            (plain.iter().sum::<f32>() + rest.0, turned.iter().sum::<f32>() + rest.1)
        };
        let ((plain_re, turned_re), (plain_im, turned_im)) = (sums(&re), sums(&im));
        let sum = Complex32::new(-turned_re - plain_im, -turned_im + plain_re);
        out[k.rem_euclid(T_U as i32) as usize] = sum * Complex32::from_polar((PI * d).sin() / n, -PI * d);
    }
    out
}

/// A code on the comb beside a stronger one's (`SPILT_DB`) whose carriers go
/// with the nearest one of that code, all of them the same way, is made of it:
/// what changes a carrier over the null symbol (its level, its phase) puts the
/// same part of it on those beside. A transmitter's own go by the phase
/// reference symbol, any way against those beside them: 0.7 to 0.9 for spill 35
/// to 45 dB under its code, 0.2 and seldom over 0.4 for a transmitter's own.
/// (Of two groups in common the other two are not made of it.)
const SPILT_DB: f32 = 20.0;
const SPILT: f32 = 0.55;

fn drop_spilt(codes: &mut Vec<TiiCode>, known: &[TiiCode], beside: &[[Complex32; 3]]) {
    let strong: Vec<(u8, u8, f32)> = codes.iter().chain(known).map(|c| (c.main, c.sub, c.strength)).collect();
    let factor = 10f32.powf(SPILT_DB / 10.0);
    codes.retain(|c| {
        !strong.iter().any(|&(main, sub, strength)| {
            if (sub as i32 - c.sub as i32).abs() != 1 || strength < factor * c.strength {
                return false;
            }
            let shared = tii_pattern(main) & tii_pattern(c.main);
            // (`beside` holds a pair against the one after it)
            let (first, far) = if sub < c.sub { (sub as usize, 1) } else { (c.sub as usize, 2) };
            let together = |n: usize| {
                let v = (0..8usize)
                    .filter(|g| shared & (0x80 >> g) != 0)
                    .flat_map(|g| (0..4).map(move |j| beside[j * PAIRS + first + 24 * g][n]));
                v.fold((Complex32::new(0.0, 0.0), 0.0f32), |(sum, all), z| (sum + z, all + z.norm()))
            };
            let ((a, all_a), (b, all_b)) = (together(0), together(far));
            shared.count_ones() >= 3 && a.norm() + b.norm() >= SPILT * (all_a + all_b).max(1e-30)
        })
    });
}

/// The largest offset corrected (parts of the carrier spacing).
const SPILL_MAX: f32 = 0.1;
/// Offsets from this on start the window again when first found: what was
/// summed before holds the spill.
const SPILL_ANEW: f32 = 0.003;

/// What the frames without codes hold well over their noise (spurs, a
/// carrier of analogue TV) is taken off the code frames' pair: only the
/// excess over this many times the noise, so a pair's noise stays as it is
/// (taking off all of it cost 1 dB of sensitivity in a test of weak codes).
const EXCESS: f32 = 2.0;

/// Frames a result is summed over (about 25 s, half of them with the codes):
/// the noise of the summed pair products grows with the square root of the
/// frames, a code with the frames. Measured on 18 recordings (2026-12-15),
/// codes of the transmitter list per result: 16 frames 1.86, 64 frames 2.65,
/// 256 frames 2.95, 256 by parity 3.16; no code of no transmitter in any.
pub const WINDOW: usize = 256;

pub struct TiiDecoder {
    /// The sums of the frames since the last result, by parity: pair products
    /// per block and pair (block * PAIRS + pair), the same with the phase
    /// reference difference of each pair taken out (the second carrier with a
    /// phase of its own), carrier powers.
    cur: [Half; 2],
    /// Parity of the next frame.
    parity: usize,
    /// The strongest code of the last result, what it spills, and what its
    /// carriers are off their bins besides the clock (what is left of the
    /// frequency error): the same for every transmitter.
    strongest: Option<(u8, u8)>,
    pub(crate) off: f32,
    /// Whether that is known since the restart.
    off_known: bool,
    /// The codes of the last result: a code is told when two results in a
    /// row have it (one result alone: a moment of interference).
    prev: Vec<(u8, u8)>,
    /// That difference, per block and pair (block * PAIRS + pair).
    turn: Vec<Complex32>,
    frames: usize,
    /// The null symbols themselves, for codes made of two others.
    mix: TiiMix,
    /// The last stretches, the window of a result (`WINDOW` frames at most).
    past: VecDeque<Stretch>,
    /// Frames still to leave out (`SETTLE_FRAMES` after a restart).
    settle: usize,
    /// The pair carrier power and the noise of the last frames of each parity.
    recent_power: [VecDeque<f64>; 2],
    recent_noise: [VecDeque<f64>; 2],
    /// A null symbol over this many times its parity's usual power is left out.
    burst: f64,
    /// Null symbols left out so far as bursts.
    bursts: u64,
    /// Frames between results.
    pub integration: usize,
    /// Frames a result is summed over (a multiple of `integration`, rounded up).
    pub window: usize,
    pub mode: TiiMode,
    /// Last integrated pair magnitudes (192 values), for the spectrum plot.
    pub last_pairs: Vec<f32>,
}

impl Default for TiiDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl TiiDecoder {
    pub fn new() -> Self {
        // (carriers of the blocks: -768, -384, 1, 385; a quadrant of pi/2 each)
        let turn = [-768i32, -384, 1, 385]
            .iter()
            .flat_map(|&k| (0..PAIRS as i32).map(move |i| k + 2 * i))
            .map(|k| match (prs_phase_quadrant(k) - prs_phase_quadrant(k + 1)) & 3 {
                0 => Complex32::new(1.0, 0.0),
                1 => Complex32::new(0.0, -1.0),
                2 => Complex32::new(-1.0, 0.0),
                _ => Complex32::new(0.0, 1.0),
            })
            .collect();
        TiiDecoder {
            cur: [Half::new(), Half::new()],
            parity: 0,
            strongest: None,
            off: 0.0,
            off_known: false,
            prev: Vec::new(),
            turn,
            frames: 0,
            mix: TiiMix::new(),
            past: VecDeque::new(),
            settle: SETTLE_FRAMES,
            recent_power: [VecDeque::new(), VecDeque::new()],
            recent_noise: [VecDeque::new(), VecDeque::new()],
            burst: BURST,
            bursts: 0,
            integration: 16,
            window: WINDOW,
            mode: TiiMode::Sensitive,
            last_pairs: vec![0.0; PAIRS],
        }
    }

    pub fn reset(&mut self) {
        self.past.clear();
        self.mix.restart();
        self.clear_stretch();
        self.prev.clear();
        self.recent_power.iter_mut().chain(self.recent_noise.iter_mut()).for_each(VecDeque::clear);
    }

    fn clear_stretch(&mut self) {
        self.cur = [Half::new(), Half::new()];
        self.frames = 0;
    }

    /// The tuner's gain changed: what was summed goes, a few frames are left out.
    /// The codes of the last result still confirm the next one: the same
    /// signal, and no result without its transmitters (with the AGC stepping
    /// every half a minute, the list went empty as often).
    pub fn gain_changed(&mut self) {
        self.past.clear();
        self.mix.clear();
        self.clear_stretch();
        self.recent_power.iter_mut().chain(self.recent_noise.iter_mut()).for_each(VecDeque::clear);
        self.settle = self.settle.max(GAIN_SETTLE);
    }

    /// Another signal (a retune, synchronisation regained): the frames of the
    /// next moments are left out until the frequency has settled.
    pub fn restart(&mut self) {
        self.reset();
        self.settle = SETTLE_FRAMES;
        self.strongest = None;
        self.off = 0.0;
        self.off_known = false;
    }

    /// Feed the FFT of a null symbol; returns detected codes after each integration period.
    pub fn push(&mut self, null_fft: &[Complex32]) -> Option<Vec<TiiCode>> {
        self.push_at(null_fft, 0.0, 0.0)
    }

    /// The same with the offset of the sample clock and the place of the window
    /// (`Frame::clock`, `Frame::place`).
    pub fn push_at(&mut self, null_fft: &[Complex32], clock: f32, place: f64) -> Option<Vec<TiiCode>> {
        debug_assert_eq!(null_fft.len(), T_U);
        if self.settle > 0 {
            self.settle -= 1;
            return None;
        }
        let null_fft = &on_carriers(null_fft, clock, self.off)[..];
        const STARTS: [usize; 4] = [T_U - 768, T_U - 384, 1, 385];
        // the frame's power on the pair carriers and its noise (the median
        // carrier: most carry no code), against the usual ones of its parity;
        // both go into the history, so a level that stays is let in again
        let mut carriers: Vec<f32> = STARTS.iter().flat_map(|&k| &null_fft[k..k + 2 * PAIRS]).map(|c| c.norm_sqr()).collect();
        let power: f64 = carriers.iter().map(|&p| p as f64).sum();
        let mid = carriers.len() / 2;
        let noise = *carriers.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1 as f64;
        let (usual_power, usual_noise) = (usual(&self.recent_power[self.parity]), usual(&self.recent_noise[self.parity]));
        remember(&mut self.recent_power[self.parity], power);
        remember(&mut self.recent_noise[self.parity], noise);
        if usual_power.is_some_and(|u| power > self.burst * u) {
            self.bursts += 1;
        } else {
            // a frame noisier than usual counts less, by its noise (the sum of
            // the frames weighed by their signal to noise, as a receiver
            // combining branches does): a burst over the band, interference
            // coming and going in a car, a gain step; a quieter one no more
            // than usual (its own noise is a sample of 1536 carriers, a few
            // percent off). On 18 recordings: codes of the transmitter list per
            // result 3.08 -> 3.12, in a car 4.38 -> 4.75.
            let w = (1.0 / noise.max(usual_noise.unwrap_or(0.0)).max(1e-30)) as f32;
            let h = &mut self.cur[self.parity];
            for (j, &k) in STARTS.iter().enumerate() {
                for i in 0..PAIRS {
                    let (a, b) = (null_fft[k + 2 * i], null_fft[k + 2 * i + 1]);
                    let p = a * b.conj() * w;
                    h.acc[j * PAIRS + i] += p;
                    if i + 1 < PAIRS {
                        let (c, d) = (null_fft[k + 2 * i + 2], null_fft[k + 2 * i + 3]);
                        let sum = &mut h.beside[j * PAIRS + i];
                        sum[0] += c * b.conj() * w;
                        sum[1] += d * b.conj() * w;
                        sum[2] += c * a.conj() * w;
                    }
                    h.acc_own[j * PAIRS + i] += p * self.turn[j * PAIRS + i];
                    h.first[i] += (a.norm_sqr() * w) as f64;
                    h.second[i] += (b.norm_sqr() * w) as f64;
                }
            }
            h.frames += 1;
            self.mix.push(self.parity, null_fft, w, place);
        }
        self.parity ^= 1;
        self.frames += 1;
        if self.frames % 2 == 1 {
            self.mix.work();
        }
        if self.frames < self.integration {
            return None;
        }
        // the stretch joins the window, the oldest leaves it (after a restart the
        // window grows: early results from fewer frames, for a scan)
        let halves = std::mem::replace(&mut self.cur, [Half::new(), Half::new()]);
        self.past.push_back(Stretch { halves });
        self.clear_stretch();
        let keep = self.window.div_ceil(self.integration.max(1)).max(1);
        while self.past.len() > (keep * LONG).min(LONG_STRETCHES).max(keep) {
            self.past.pop_front();
        }
        let total = |stretches: &[&Stretch]| -> (Half, Half, usize) {
            let mut tot = [Half::new(), Half::new()];
            for st in stretches {
                tot[0].add(&st.halves[0]);
                tot[1].add(&st.halves[1]);
            }
            // the parity with the codes: their pair products on top of the noise
            let [a, b] = tot;
            if a.coherent() >= b.coherent() {
                (a, b, 0)
            } else {
                (b, a, 1)
            }
        };
        let all: Vec<&Stretch> = self.past.iter().collect();
        let (on, off, parity) = total(&all[all.len().saturating_sub(keep)..]);
        let w = Window::of(&on, &off, &self.turn);
        self.last_pairs = w.mags.iter().zip(&w.mags_own).map(|(a, b)| a.max(*b) / w.frames.max(1) as f32).collect();
        // (the codes found at the full thresholds, the rest by the low tier)
        let mut full = Vec::new();
        let mut codes = self.codes_of(&w, &[], &mut full);
        // the long window (once there is more than the window), for weaker
        // codes on the combs still free: strengths as if of the window
        if all.len() > keep {
            let (on, off, _) = total(&all);
            let lw = Window::of(&on, &off, &self.turn);
            let scale = w.frames as f32 / lw.frames.max(1) as f32;
            for mut c in self.codes_of(&lw, &codes, &mut full) {
                if !codes.iter().any(|x| x.sub == c.sub) {
                    c.strength *= scale;
                    c.snr_db = own_snr(c.main, c.sub, &lw.carriers);
                    codes.push(c);
                }
            }
        }
        drop_leakage(&mut codes);
        drop_copies(&mut codes, &full);
        codes.sort_by(|a, b| b.strength.total_cmp(&a.strength));
        if self.follow_offset(codes.first().map(|c| (c.main, c.sub))) {
            codes.truncate(1);
        }
        // (told once the result before had it too, and nothing but its transmitter
        // makes it)
        let now: Vec<(u8, u8)> = codes.iter().map(|c| (c.main, c.sub)).collect();
        let mut certain = self.mix.judge(parity, &now).into_iter();
        // (and not made by the stronger ones)
        let strongest = codes.first().map_or(0.0, |c| c.strength).max(1e-30);
        let powers: Vec<(u8, u8, f32)> = codes.iter().map(|c| (c.main, c.sub, c.strength / strongest)).collect();
        let sent: Vec<bool> = now.iter().map(|&c| self.mix.sent(c) == Some(true)).collect();
        let mut sent = sent.into_iter();
        self.mix.make(&powers);
        codes.retain(|c| {
            let (certain, sent) = (certain.next().unwrap_or(false), sent.next().unwrap_or(false));
            certain && sent && self.prev.contains(&(c.main, c.sub))
        });
        self.prev = now;
        let max = codes.iter().map(|c| c.strength).fold(0.0, f32::max);
        codes.iter_mut().for_each(|c| c.level_db = 10.0 * (c.strength / max).log10());
        for c in codes.iter_mut().filter(|c| c.snr_db.is_none()) {
            c.snr_db = own_snr(c.main, c.sub, &w.carriers);
        }
        Some(codes)
    }

    /// The offset of the strongest code from the fit to its last frames; true when
    /// the window starts again for it: what this result found beside the
    /// strongest code may be its spill.
    fn follow_offset(&mut self, strongest: Option<(u8, u8)>) -> bool {
        let mut anew = false;
        if let Some((o, variance)) = self.mix.collect().filter(|_| self.strongest == strongest) {
            self.off = (self.off + if self.off_known { 0.5 * o } else { o }).clamp(-SPILL_MAX, SPILL_MAX);
            // (ten times its noise: less spills nothing that passes for a code)
            if !self.off_known && o.abs() >= SPILL_ANEW && o * o > 100.0 * variance {
                self.past.clear();
                self.mix.clear();
                self.clear_stretch();
                anew = true;
            }
            self.off_known = true;
        }
        self.strongest = strongest;
        anew
    }

    /// The codes of a window: any pattern at the full thresholds, then the
    /// patterns found (here or in `known`) on the combs still free at the
    /// lower ones, then two codes on one comb. `full` gets the codes found at
    /// the full thresholds (not by the low tier).
    fn codes_of(&self, w: &Window, known: &[TiiCode], full: &mut Vec<(u8, u8)>) -> Vec<TiiCode> {
        // (a comb gives one code: the stronger of the two ways)
        let mut codes = Vec::new();
        let merge = |codes: &mut Vec<TiiCode>, found: Vec<TiiCode>| {
            for c in found {
                match codes.iter_mut().find(|x| x.sub == c.sub) {
                    Some(x) if x.strength >= c.strength => {}
                    Some(x) => *x = c,
                    None => codes.push(c),
                }
            }
        };
        merge(&mut codes, self.detect(&w.mags, &w.blocks, &w.pc, w.noise, &w.sym, w.spread, w.background, full));
        merge(&mut codes, self.detect(&w.mags_own, &w.blocks_own, &w.pc_own, w.noise_own, &w.sym, w.spread, w.background_own, full));
        // (patterns of the full thresholds only: those of the low tier made the
        // second pass find leakage of a strong code with them, 2026-12-17)
        let mut mains: Vec<u8> = codes.iter().chain(known).filter(|c| full.contains(&(c.main, c.sub))).map(|c| c.main).collect();
        mains.sort_unstable();
        mains.dedup();
        if !mains.is_empty() {
            let mut second = Vec::new();
            merge(&mut second, self.detect_known(&w.mags, &w.blocks, &w.pc, &mains, w.noise, &w.sym, w.spread, full));
            merge(&mut second, self.detect_known(&w.mags_own, &w.blocks_own, &w.pc_own, &mains, w.noise_own, &w.sym, w.spread, full));
            for c in second {
                if !codes.iter().any(|x| x.sub == c.sub) {
                    codes.push(c);
                }
            }
        }
        // two transmitters on one of the combs still free
        let taken = codes.iter().fold(0u32, |m, c| m | 1 << c.sub);
        let pairs = [
            self.detect_pair(&w.mags, &w.blocks, &w.pc, w.noise, taken),
            self.detect_pair(&w.mags_own, &w.blocks_own, &w.pc_own, w.noise_own, taken),
        ];
        for [a, b] in pairs.into_iter().flatten() {
            let lit = tii_pattern(a.main) | tii_pattern(b.main);
            let lit: Vec<usize> = (0..8).filter(|g| lit & (0x80 >> g) != 0).collect();
            if !codes.iter().any(|x| x.sub == a.sub) && has_power(&w.sym, w.spread, a.sub as usize, &lit) {
                full.extend([(a.main, a.sub), (b.main, b.sub)]);
                codes.extend([a, b]);
            }
        }
        drop_spilt(&mut codes, known, &w.beside);
        codes
    }

    /// No other group of the comb carries power like the code's: the power of
    /// a pair (code frames less the others) does not depend on how a
    /// transmitter phases the second carrier, the pair products do. Two
    /// transmitters of one comb light up to eight groups; the products of the
    /// way that does not fit them come out at random levels, and four of the
    /// lit groups could pass as a code of neither (measured: two codes of one
    /// comb at the same level gave a third in every result).
    fn occupancy_fits(sym: &[(f32, f32)], spread: f32, comb: usize, groups: &[usize]) -> bool {
        if spread <= 0.0 {
            return true;
        }
        let e = |b: usize| {
            let (a, c) = sym[comb + 24 * b];
            a + c
        };
        let weakest = groups.iter().map(|&b| e(b)).fold(f32::MAX, f32::min);
        let limit = (0.5 * weakest).max(4.0 * spread);
        (0..8).filter(|b| !groups.contains(b)).all(|b| e(b) < limit)
    }

    /// Whether the pairs `groups` of `comb` come from the four blocks as a
    /// code's do (see `ONE_BLOCK`); `alone`: `lit_alone`.
    fn blocks_alike(blocks: &[f32], comb: usize, groups: &[usize], alone: bool) -> bool {
        // (the block bringing the most of each pair, and its share)
        let shares: Vec<(usize, f32)> = groups
            .iter()
            .map(|&b| {
                let m = [0, 1, 2, 3].map(|j| blocks[j * PAIRS + comb + 24 * b]);
                let (j, top) = m.iter().enumerate().fold((0, 0.0f32), |a, (j, &x)| if x > a.1 { (j, x) } else { a });
                (j, top / m.iter().sum::<f32>().max(1e-12))
            })
            .collect();
        let apart = shares.iter().any(|a| a.1 > ONE_BLOCK && shares.iter().any(|b| b.1 > ONE_BLOCK && b.0 != a.0));
        let mean = shares.iter().map(|s| s.1).sum::<f32>() / shares.len().max(1) as f32;
        (!apart || alone && mean <= ONE_BLOCK_MEAN) && !shares.iter().any(|s| s.1 > SPUR)
    }

    /// The second pass: the patterns `mains` already found, on every comb, at
    /// the lower thresholds. A pattern given in advance is one of 70 fewer
    /// guesses: noise passing a known one's four carriers is rare where it
    /// often makes some pattern of the 70 (measured: lower thresholds for every
    /// pattern gave codes of no transmitter in 8 % of results, mostly a wrong
    /// pattern on the comb of a weak real code).
    #[allow(clippy::too_many_arguments)]
    fn detect_known(
        &self,
        mags: &[f32],
        blocks: &[f32],
        pc: &[Complex32],
        mains: &[u8],
        noise: f32,
        sym: &[(f32, f32)],
        spread: f32,
        full: &mut Vec<(u8, u8)>,
    ) -> Vec<TiiCode> {
        let (min_ratio, min_gap) = match self.mode {
            TiiMode::Sensitive => (2.0, 1.3),
            TiiMode::Reliable => (4.0, 1.8),
        };
        let mut found: Vec<TiiCode> = Vec::new();
        for comb in 0..24usize {
            let v: Vec<f32> = (0..8).map(|b| mags[comb + 24 * b]).collect();
            for &main in mains {
                let pattern = tii_pattern(main);
                let (ins, outs): (Vec<usize>, Vec<usize>) = (0..8).partition(|b| pattern & (0x80 >> b) != 0);
                let weakest = ins.iter().map(|&b| v[b]).fold(f32::MAX, f32::min);
                let strongest = ins.iter().map(|&b| v[b]).fold(0.0, f32::max);
                let other = outs.iter().map(|&b| v[b]).fold(0.0, f32::max);
                let at_full = weakest >= min_ratio * noise && weakest >= min_gap * other.max(noise);
                let low = self.mode == TiiMode::Sensitive
                    && weakest >= LOW_KNOWN_RATIO * noise
                    && weakest >= LOW_KNOWN_GAP * other
                    && coherence(pc, comb, &ins) >= LOW_COHERENCE
                    && power_excess(sym, spread, comb, &ins) >= LOW_POWER;
                if !(at_full || low) || mixed(strongest, weakest, other.max(noise)) {
                    continue;
                }
                if !Self::blocks_alike(blocks, comb, &ins, lit_alone(sym, spread, comb, &ins))
                    || !Self::occupancy_fits(sym, spread, comb, &ins)
                {
                    continue;
                }
                if coherence(pc, comb, &ins) < COHERENCE || !has_power(sym, spread, comb, &ins) {
                    continue;
                }
                let strength = ins.iter().map(|&b| v[b]).sum::<f32>() / 4.0;
                if found.iter().any(|c| c.sub as usize == comb && c.strength >= strength) {
                    continue;
                }
                found.retain(|c| c.sub as usize != comb);
                if at_full {
                    full.push((main, comb as u8));
                }
                found.push(TiiCode {
                    main,
                    sub: comb as u8,
                    level_db: 0.0,
                    strength,
                    margin_db: 10.0 * (weakest / noise).log10(),
                    snr_db: None,
                });
            }
        }
        found
    }

    /// Two transmitters on one comb (codes of two networks, or two of one far
    /// apart): neither passes as a code, the groups of the other being lit.
    /// Each has its own phase in the pair products (the delay between
    /// neighbouring carriers: 2 pi x 1 kHz x the difference of their delays,
    /// 0.6 rad for 30 km) and its own level: the lit groups are split into two
    /// patterns, each of one phase and level, the groups they share holding
    /// the sum of both. Only a split clearly better than any other counts; two
    /// of one level and one phase cannot be told apart. `taken`: the combs that
    /// have a code already (a bit each), left out.
    fn detect_pair(&self, mags: &[f32], blocks: &[f32], pc: &[Complex32], noise: f32, taken: u32) -> Vec<[TiiCode; 2]> {
        // (the groups of the stronger code at the full thresholds, those of the
        // weaker one at the lower ones of a known pattern)
        let (min_ratio, low, gap): (f32, f32, f32) = match self.mode {
            TiiMode::Sensitive => (3.0, 2.0, 1.3),
            TiiMode::Reliable => (8.0, 4.0, 1.8),
        };
        let groups = |p: u8| -> Vec<usize> { (0..8).filter(|b| p & (0x80 >> b) != 0).collect() };
        let mut found = Vec::new();
        for comb in (0..24usize).filter(|c| taken & (1 << c) == 0) {
            let v: Vec<f32> = (0..8).map(|b| mags[comb + 24 * b]).collect();
            let strong = (0..8).filter(|&b| v[b] >= min_ratio * noise).fold(0u8, |m, b| m | (0x80 >> b));
            let weak = (0..8).filter(|&b| v[b] >= low * noise).fold(0u8, |m, b| m | (0x80 >> b));
            if strong.count_ones() < 3 || weak.count_ones() < 5 {
                continue;
            }
            let total_of = |mask: u8| groups(mask).iter().map(|&b| pc[comb + 24 * b].norm_sqr()).sum::<f32>();
            // (misfit of a split: each group against its pattern's mean, the
            // shared ones against the sum of both; over the power of the groups)
            let mut fits: Vec<(f32, u8, u8, Complex32, Complex32)> = Vec::new();
            for m1 in 0..70u8 {
                for m2 in m1 + 1..70u8 {
                    let (p1, p2) = (tii_pattern(m1), tii_pattern(m2));
                    let mask = p1 | p2;
                    if mask & strong != strong || mask & !weak != 0 || mask.count_ones() < 5 {
                        continue;
                    }
                    let lit = groups(mask);
                    let weakest = lit.iter().map(|&b| v[b]).fold(f32::MAX, f32::min);
                    let other = (0..8).filter(|b| !lit.contains(b)).map(|b| v[b]).fold(0.0, f32::max);
                    if weakest < gap * other.max(noise) || !Self::blocks_alike(blocks, comb, &lit, false) {
                        continue;
                    }
                    let (a, b, shared) = (groups(p1 & !p2), groups(p2 & !p1), groups(p1 & p2));
                    if a.len() < 2 || b.len() < 2 || coherence(pc, comb, &a) < COHERENCE || coherence(pc, comb, &b) < COHERENCE {
                        continue;
                    }
                    let mean = |g: &[usize]| g.iter().map(|&x| pc[comb + 24 * x]).sum::<Complex32>() / g.len() as f32;
                    let (ca, cb) = (mean(&a), mean(&b));
                    let miss = |g: &[usize], c: Complex32| g.iter().map(|&x| (pc[comb + 24 * x] - c).norm_sqr()).sum::<f32>();
                    let misfit = (miss(&a, ca) + miss(&b, cb) + miss(&shared, ca + cb)) / total_of(mask).max(1e-30);
                    fits.push((misfit, m1, m2, ca, cb));
                }
            }
            fits.sort_by(|x, y| x.0.total_cmp(&y.0));
            let Some(&(misfit, m1, m2, ca, cb)) = fits.first() else { continue };
            let next = fits.get(1).map_or(f32::INFINITY, |f| f.0);
            if misfit > PAIR_MISFIT
                || next < PAIR_APART * misfit
                || ca.norm().max(cb.norm()) < min_ratio * noise
                || ca.norm().min(cb.norm()) < low * noise
            {
                continue;
            }
            let code = |main: u8, c: Complex32| TiiCode {
                main,
                sub: comb as u8,
                level_db: 0.0,
                strength: c.norm(),
                margin_db: 10.0 * (c.norm() / noise).log10(),
                snr_db: None,
            };
            found.push([code(m1, ca), code(m2, cb)]);
        }
        found
    }

    /// `blocks`: the magnitudes of each block (block * PAIRS + pair) that
    /// `mags` sums; `background`: whether the power tier runs
    /// (`POWER_BACKGROUND`); `full` gets the codes found at the full thresholds.
    #[allow(clippy::too_many_arguments)]
    fn detect(
        &self,
        mags: &[f32],
        blocks: &[f32],
        pc: &[Complex32],
        noise: f32,
        sym: &[(f32, f32)],
        spread: f32,
        background: bool,
        full: &mut Vec<(u8, u8)>,
    ) -> Vec<TiiCode> {
        let (min_ratio, min_gap) = match self.mode {
            // (measured 2026-12-15: by parity, 3.0/1.5 found a code 20 dB under
            // the local one in every result, 4.0/1.8 in 70 %, neither a false code)
            TiiMode::Sensitive => (3.0, 1.5),
            TiiMode::Reliable => (8.0, 3.0),
        };
        let background = background && self.mode == TiiMode::Sensitive;
        let mut found = Vec::new();
        for comb in 0..24usize {
            let v: Vec<f32> = (0..8).map(|b| mags[comb + 24 * b]).collect();
            let mut idx: Vec<usize> = (0..8).collect();
            idx.sort_by(|&a, &b| v[b].total_cmp(&v[a]));
            let fourth = v[idx[3]];
            let fifth = v[idx[4]];
            let at_full = fourth >= min_ratio * noise && fourth >= min_gap * fifth.max(noise);
            let low = self.mode == TiiMode::Sensitive
                && fourth >= LOW_RATIO * noise
                && fourth >= LOW_GAP * fifth
                && coherence(pc, comb, &idx[..4]) >= LOW_COHERENCE
                && power_excess(sym, spread, comb, &idx[..4]) >= LOW_POWER;
            // (the power tier: groups of their own choice, the background taken off)
            let by_power = if at_full || low || !background { None } else { power_tier(pc, sym, spread, noise, comb) };
            if !(at_full || low || by_power.is_some()) || (by_power.is_none() && mixed(v[idx[0]], fourth, fifth.max(noise))) {
                continue;
            }
            let groups = by_power.clone().unwrap_or_else(|| idx[..4].to_vec());
            if !Self::blocks_alike(blocks, comb, &groups, lit_alone(sym, spread, comb, &groups))
                || !Self::occupancy_fits(sym, spread, comb, &groups)
            {
                continue;
            }
            if by_power.is_none() && coherence(pc, comb, &groups) < COHERENCE || !has_power(sym, spread, comb, &groups) {
                continue;
            }
            let mut pattern = 0u8;
            for &b in &groups {
                pattern |= 0x80 >> b;
            }
            if let Some(main) = pattern_to_main(pattern) {
                if at_full {
                    full.push((main, comb as u8));
                }
                let strength: f32 = groups.iter().map(|&b| v[b]).sum::<f32>() / 4.0;
                found.push(TiiCode {
                    main,
                    sub: comb as u8,
                    level_db: 0.0,
                    strength,
                    margin_db: 10.0 * (fourth / noise).log10(),
                    snr_db: None,
                });
            }
        }
        if let Some(max) = found.iter().map(|c| c.strength).reduce(f32::max) {
            for c in found.iter_mut() {
                c.level_db = 10.0 * (c.strength / max).log10();
            }
        }
        found.sort_by(|a, b| b.strength.total_cmp(&a.strength));
        found
    }
}

/// The four carriers of a code are within this of each other (summed pair
/// products: a power, 6 dB). Four that are not are of two transmitters of one
/// comb: a strong code with a carrier faded and a weak carrier of another in
/// its place made up the code of a transmitter elsewhere (one 587 km away
/// beside a dozen within 100 km). Measured on air (one site, six codes of three
/// multiplexes over 90 s, 2026-11-29): at most 2.9.
const SPREAD: f32 = 4.0;

/// Whether the groups of a code are further apart than `SPREAD` and may be of
/// two: not when the weakest is still nearer to the strongest than to what
/// lies under the four (as ratios): the paths of one strong transmitter can put
/// its groups 6 apart, with everything else far under the weakest.
fn mixed(strongest: f32, weakest: f32, under: f32) -> bool {
    strongest > SPREAD * weakest && strongest * under > weakest * weakest
}

/// A code's pairs repeat in the four blocks; spurs, the LO and narrow
/// interferers of a receiver are each in one. A receiver with such in its null
/// symbol made up codes in a third of its results from a transmitter sending
/// no TII, each pair of them 0.86 to 1.0 of its level from one block, not the
/// same one for all four (2026-11-29). Codes on air (four recordings, eight
/// codes, 369 results): a block fading takes all the pairs of a code alike,
/// never two pairs over 0.5 from different blocks, no pair over 0.88 from one.
/// So: no code with two pairs over `ONE_BLOCK` from different blocks, or one
/// over `SPUR`. But strong echoes from 10 us on fade the pairs of one block
/// apart from each other: a pair over `ONE_BLOCK` is then a common thing (one
/// in four), and a transmitter that stands in such echoes would never be told.
/// Where nothing but the four pairs is lit (`lit_alone`) their shares count
/// together: 0.52 on average with fades, up to `ONE_BLOCK_MEAN`.
const ONE_BLOCK: f32 = 0.6;
const ONE_BLOCK_MEAN: f32 = 0.75;
const SPUR: f32 = 0.95;

/// A code's groups are lit alone on their comb: each `LIT` spreads over the
/// median pair, no other at a tenth of the weakest of them.
const LIT: f32 = 10.0;
const UNLIT: f32 = 0.1;

fn lit_alone(sym: &[(f32, f32)], spread: f32, comb: usize, groups: &[usize]) -> bool {
    let e = |b: usize| sym[comb + 24 * b].0 + sym[comb + 24 * b].1;
    let weakest = groups.iter().map(|&b| e(b)).fold(f32::MAX, f32::min);
    spread > 0.0 && weakest >= LIT * spread && (0..8).filter(|b| !groups.contains(b)).all(|b| e(b) <= UNLIT * weakest)
}

/// Two codes on one comb (`detect_pair`): the best split explains the lit
/// groups but for this share of their power, and the next best leaves at least
/// `PAIR_APART` times as much. Measured on the polygon (two codes 12 to 16 dB
/// under the local one, 1 rad apart, or 3 dB): right splits 0.003 to 0.031;
/// a wrong one of two codes 0.1 rad apart, from a window not yet full, 0.094.
const PAIR_MISFIT: f32 = 0.06;
const PAIR_APART: f32 = 2.0;

/// A code at least `LEAK_DB` weaker than another within `LEAK_COMBS` combs of
/// it is made of that one's carriers: leakage of a strong local into the combs
/// beside its own (a frequency error, distortion in a transmitter), 17 to 35
/// dB under it on air (2026-12-09: a recording near a transmitter gave
/// six such codes, none of a transmitter, in the combs next to its own, one
/// or two away, each of another pattern). Not further: a real transmitter
/// three combs from one 20 to 25 dB stronger came out as leakage at four. Not
/// of the same pattern: a network numbers its transmitters on neighbouring
/// combs, and one 20 dB under its neighbour was taken for leakage (on air
/// 2026-12-15).
const LEAK_DB: f32 = 20.0;
const LEAK_COMBS: i32 = 2;

fn drop_leakage(codes: &mut Vec<TiiCode>) {
    let strong: Vec<(i32, u8, f32)> = codes.iter().map(|c| (c.sub as i32, c.main, c.strength)).collect();
    let factor = 10f32.powf(LEAK_DB / 10.0);
    codes.retain(|c| {
        let comb = c.sub as i32;
        !strong.iter().any(|&(s, m, st)| s != comb && m != c.main && (s - comb).abs() <= LEAK_COMBS && st >= factor * c.strength)
    });
}

/// A code of the low tier that is the pairs of a code at least `COPY_DB`
/// stronger, moved by up to `COPY_PAIRS` pairs, or mirrored around the centre
/// and moved as much, is made of that one's carriers: phase noise and a
/// frequency step spread a strong code over the pairs beside its own (the
/// same pattern on the next combs, the pattern moved by a group past comb 23),
/// an IQ imbalance mirrors it (moved by twice the frequency error). Measured
/// (2026-12-17, synthetic networks and a recording with an image added): such
/// copies 30 to 46 dB under the strong code, in phase and with power, passed
/// the low tier in every result. Codes of the full thresholds stay as they
/// were (`drop_leakage`): a network numbers its transmitters on neighbouring
/// combs.
const COPY_DB: f32 = 20.0;
const COPY_PAIRS: i32 = 12;

/// The pairs of a code (0..PAIRS), in order.
fn code_pairs(main: u8, sub: u8) -> Vec<i32> {
    (0..8).filter(|b| tii_pattern(main) & (0x80 >> b) != 0).map(|b| sub as i32 + 24 * b).collect()
}

fn is_copy(strong: &[i32], weak: &[i32]) -> bool {
    let last = PAIRS as i32 - 1;
    (-COPY_PAIRS..=COPY_PAIRS).any(|d| {
        let mut moved: Vec<i32> = strong.iter().map(|p| p + d).collect();
        let mut mirrored: Vec<i32> = strong.iter().map(|p| last - p + d).collect();
        moved.sort_unstable();
        mirrored.sort_unstable();
        (d != 0 && moved == weak) || mirrored == weak
    })
}

/// Leaves out the codes of the low tier (not in `full`) that are copies of a
/// stronger one (see `COPY_DB`).
fn drop_copies(codes: &mut Vec<TiiCode>, full: &[(u8, u8)]) {
    let factor = 10f32.powf(COPY_DB / 10.0);
    let strong: Vec<(Vec<i32>, f32)> = codes.iter().map(|c| (code_pairs(c.main, c.sub), c.strength)).collect();
    codes.retain(|c| {
        if full.contains(&(c.main, c.sub)) {
            return true;
        }
        let own = code_pairs(c.main, c.sub);
        !strong.iter().any(|(p, st)| *st >= factor * c.strength && is_copy(p, &own))
    });
}

/// Power of a TII carrier over a data carrier of the same transmitter, in dB.
/// Measured (2026-12-13, noise from the unused pairs): two recordings of
/// different networks (four transmitters at 26 dB, and one strong with two weak
/// at 18 dB), with added noise down to 10 dB: the codes summed came within 1 dB
/// of the multiplex SNR at every level.
pub const TII_CARRIER_DB: f32 = -3.0;

/// A transmitter's own SNR from its TII carriers: their mean power (the pairs
/// of its pattern) less the noise there, over that noise (the median pair: most
/// pairs are unused). Power rather than the coherent pair sums of the detection:
/// those lose part of the signal where the channel phase drifts, and the loss
/// depends on the channel. Not over the mean power of the null symbol: that
/// holds the TII carriers too (32 of 1536 a code), so a strong transmitter
/// never came out over 19.8 dB, while the multiplex SNR (since 0.3.87 without
/// the TII) went on to 30 dB: the rest showed as "signal without TII".
fn own_snr(main: u8, sub: u8, carriers: &[f32]) -> Option<f32> {
    if sub >= 24 {
        return None;
    }
    let pattern = tii_pattern(main);
    let own: f32 = (0..8).filter(|b| pattern & (0x80 >> b) != 0).map(|b| carriers[sub as usize + 24 * b]).sum::<f32>() / 4.0;
    let mut sorted = carriers.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let noise = sorted[PAIRS / 2];
    let carrier = own - noise;
    if carrier <= 0.0 || noise <= 0.0 {
        return None;
    }
    let snr = 10.0 * (carrier / noise).log10() - TII_CARRIER_DB;
    Some(snr.clamp(-20.0, 60.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unit noise, code 1-2 at `level` (amplitude) with every carrier `clock` off its bin, and a click of the noise's
    /// power times `click` at a random place of each null symbol: the codes told but for 1-2, over `frames`.
    fn others_told(level: f32, clock: f64, corrected: f32, click: f64, frames: usize) -> Vec<(u8, u8)> {
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut uniform = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            ((seed >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        };
        let tau = std::f64::consts::TAU;
        let bin = |k: i32| k.rem_euclid(T_U as i32) as usize;
        let mut code = vec![Complex32::new(0.0, 0.0); T_U];
        for k0 in [-768i32, -384, 1, 385] {
            for b in (0..8).filter(|b| tii_pattern(1) & (0x80 >> b) != 0) {
                let k = k0 + 2 * (2 + 24 * b);
                for c in [k, k + 1] {
                    let off = c as f64 * clock;
                    for m in (c - 40..=c + 40).filter(|m| *m != 0 && m.abs() <= 768) {
                        let d = c as f64 + off - m as f64;
                        let g = if d.abs() < 1e-9 { 1.0 } else { (tau / 2.0 * d).sin() / (tau / 2.0 * d) };
                        let ph = tau / 2.0 * d + tau / 4.0 * prs_phase_quadrant(k) as f64 - 0.8 * c as f64;
                        code[bin(m)] += Complex32::from_polar(level * g as f32, 0.0) * Complex32::from_polar(1.0, (ph % tau) as f32);
                    }
                }
            }
        }
        let mut dec = TiiDecoder::new();
        let mut told = Vec::new();
        for f in 0..frames {
            let mut fft = vec![Complex32::new(0.0, 0.0); T_U];
            let turn = Complex32::from_polar(1.0, (tau * uniform()) as f32);
            let (at, ph) = (uniform(), tau * uniform());
            for k in (-768..=768i32).filter(|k| *k != 0) {
                let (r, p) = ((-uniform().ln()).sqrt() as f32, (tau * uniform()) as f32);
                let hit = Complex32::from_polar(click.sqrt() as f32, ((ph - tau * at * k as f64) % tau) as f32);
                fft[bin(k)] = Complex32::from_polar(r, p) + hit + if f % 2 == 0 { code[bin(k)] * turn } else { Complex32::new(0.0, 0.0) };
            }
            for c in dec.push_at(&fft, corrected, 0.0).into_iter().flatten() {
                if (c.main, c.sub) != (1, 2) && !told.contains(&(c.main, c.sub)) {
                    told.push((c.main, c.sub));
                }
            }
        }
        told
    }

    /// A clock 60 ppm off spreads a strong code over the combs beside its own: none
    /// of that is told, with the clock known or not.
    #[test]
    fn a_clock_that_is_off_makes_no_codes() {
        for known in [0.0, 30e-6, 60e-6] {
            assert_eq!(others_told(30.0, 60e-6, known, 0.0, 400), [], "known as {known}");
        }
    }

    /// A carrier off its bin comes back to it, whatever the others are.
    #[test]
    fn carriers_are_put_back_on_their_bins() {
        let (clock, off) = (60e-6f32, 0.01f32);
        let tau = std::f64::consts::TAU;
        // (whole window of a sum of carriers off their bins, against the same on them)
        let spectrum = |clock: f64, off: f64| -> Vec<Complex32> {
            let mut x = vec![Complex32::new(0.0, 0.0); T_U];
            for (i, k) in (-768i32..=768).step_by(37).filter(|k| *k != 0).enumerate() {
                let f = k as f64 * (1.0 + clock) + off;
                for (t, v) in x.iter_mut().enumerate() {
                    *v += Complex32::from_polar(1.0, ((tau * f * t as f64 / T_U as f64 + i as f64 * 1.7) % tau) as f32);
                }
            }
            rustfft::FftPlanner::new().plan_fft_forward(T_U).process(&mut x);
            x
        };
        let (got, want) = (on_carriers(&spectrum(clock as f64, off as f64), clock, off), spectrum(0.0, 0.0));
        let worst = |a: &[Complex32]| {
            (-768i32..=768)
                .filter(|k| *k != 0)
                .map(|k| k.rem_euclid(T_U as i32) as usize)
                .map(|i| (a[i] - want[i]).norm())
                .fold(0.0, f32::max)
                / T_U as f32
        };
        assert!(worst(&spectrum(clock as f64, off as f64)) > 0.05);
        assert!(worst(&got) < 0.004, "{}", worst(&got));
    }

    /// A strong code whose groups lie 6 apart (multipath) stands when nothing
    /// else is near them; with a group just under its weakest it may be of two.
    #[test]
    fn uneven_groups_of_a_strong_code_stand() {
        assert!(!mixed(8611.0, 1428.0, 60.0));
        assert!(mixed(8611.0, 1428.0, 900.0));
        assert!(!mixed(3000.0, 1000.0, 900.0));
    }

    /// Beside a code 30 dB stronger: carriers that go with its nearest one
    /// are its spill, carriers with phases of their own are a transmitter's.
    #[test]
    fn a_code_made_of_the_one_beside_it_goes() {
        let code = |sub: u8, strength: f32| TiiCode { main: 18, sub, level_db: 0.0, strength, margin_db: 0.0, snr_db: None };
        let beside = |phase: fn(usize) -> f32| -> Vec<[Complex32; 3]> {
            (0..4 * PAIRS).map(|i| [0, 1, 2].map(|n| Complex32::from_polar(1.0, phase(i * 3 + n)))).collect()
        };
        for sub in [12, 14] {
            let left = |beside: &[[Complex32; 3]]| {
                let mut codes = vec![code(13, 1000.0), code(sub, 1.0)];
                drop_spilt(&mut codes, &[], beside);
                codes.len()
            };
            assert_eq!(left(&beside(|i| 0.7 + (i % 3) as f32)), 1, "spill at {sub}");
            assert_eq!(left(&beside(|i| (i * i * 37 % 101) as f32)), 2, "a transmitter at {sub}");
        }
    }

    /// A click in every null symbol (all pair products of a frame in one
    /// phase) makes no code of the strong one's pattern or any other.
    #[test]
    fn clicks_make_no_codes() {
        assert_eq!(others_told(7.0, 0.0, 0.0, 3.0, 12_000), []);
    }

    #[test]
    fn patterns() {
        assert_eq!(tii_pattern(0), 0b0000_1111);
        assert_eq!(tii_pattern(1), 0b0001_0111);
        assert_eq!(tii_pattern(69), 0b1111_0000);
        for m in 0..70 {
            assert_eq!(pattern_to_main(tii_pattern(m)), Some(m));
        }
    }

    /// After a restart the first frames are left out: a result only after
    /// the settling and a whole integration period.
    #[test]
    fn frames_after_a_restart_left_out() {
        let fft = vec![Complex32::new(1.0, 0.0); T_U];
        let mut dec = TiiDecoder::new();
        for _ in 0..3 {
            dec.push(&fft);
        }
        dec.restart();
        for i in 0..SETTLE_FRAMES + dec.integration - 1 {
            assert!(dec.push(&fft).is_none(), "a result at frame {i}");
        }
        assert!(dec.push(&fft).is_some());
    }

    /// Null symbols with one code over unit noise, its pairs as `own` says:
    /// the second carrier with the phase reference phase of its own carrier,
    /// else with that of the first; a phase of the frame and a delay over all.
    fn code_frames(main: u8, sub: usize, power: f32, own: bool, frames: usize) -> Option<Vec<TiiCode>> {
        let mut seed = 0x9e37_79b9u64;
        let mut uniform = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 11) as f64 / (1u64 << 53) as f64).max(1e-12)
        };
        let tau = std::f32::consts::TAU;
        let mut dec = TiiDecoder::new();
        let mut codes = None;
        for f in 0..SETTLE_FRAMES + frames {
            let mut fft = vec![Complex32::new(0.0, 0.0); T_U];
            let frame = (tau as f64 * uniform()) as f32;
            for (j, k0) in [-768i32, -384, 1, 385].into_iter().enumerate() {
                let bin0 = [T_U - 768, T_U - 384, 1, 385][j];
                for bin in bin0..bin0 + 384 {
                    let (r, ph) = ((-uniform().ln()).sqrt() as f32, (tau as f64 * uniform()) as f32);
                    fft[bin] = Complex32::from_polar(r, ph);
                }
                // (TII in every other null symbol, as transmitters send it)
                for b in (0..8).filter(|b| f % 2 == 0 && tii_pattern(main) & (0x80 >> b) != 0) {
                    let i = sub + 24 * b;
                    let k = k0 + 2 * i as i32;
                    let phase = |q: i32| q as f32 * std::f32::consts::FRAC_PI_2;
                    let second = if own { prs_phase_quadrant(k + 1) } else { prs_phase_quadrant(k) };
                    // (a delay of 12 samples: the phase turns from carrier to carrier)
                    let delay = |k: i32| -tau * 12.0 * k as f32 / T_U as f32;
                    fft[bin0 + 2 * i] += Complex32::from_polar(power.sqrt(), frame + phase(prs_phase_quadrant(k)) + delay(k));
                    fft[bin0 + 2 * i + 1] += Complex32::from_polar(power.sqrt(), frame + phase(second) + delay(k + 1));
                }
            }
            codes = dec.push(&fft).or(codes);
        }
        codes
    }

    /// Null symbols with several codes (main, comb, power) over unit noise, every
    /// result in turn.
    fn codes_results(codes: &[(u8, usize, f32)], frames: usize) -> Vec<Vec<TiiCode>> {
        codes_results_with(codes, frames, &[])
    }

    /// The same, with gain changes before the given frames.
    fn codes_results_with(codes: &[(u8, usize, f32)], frames: usize, gain_changes: &[usize]) -> Vec<Vec<TiiCode>> {
        codes_results_bursts(codes, frames, gain_changes, &[], BURST)
    }

    /// The same, with noise added to the given frames (bursts: frame, power
    /// over the unit noise, share of each block's carriers from its start),
    /// and the decoder leaving out null symbols over `ratio` times the usual
    /// power.
    fn codes_results_bursts(
        codes: &[(u8, usize, f32)],
        frames: usize,
        gain_changes: &[usize],
        bursts: &[(usize, f32, f32)],
        ratio: f64,
    ) -> Vec<Vec<TiiCode>> {
        let mut seed = 0x51ed_270bu64;
        let mut uniform = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 11) as f64 / (1u64 << 53) as f64).max(1e-12)
        };
        let tau = std::f32::consts::TAU;
        let mut dec = TiiDecoder::new();
        dec.burst = ratio;
        let mut out = Vec::new();
        for f in 0..SETTLE_FRAMES + frames {
            if f >= SETTLE_FRAMES && gain_changes.contains(&(f - SETTLE_FRAMES)) {
                dec.gain_changed();
            }
            let (extra, share) = bursts.iter().find(|b| f >= SETTLE_FRAMES && b.0 == f - SETTLE_FRAMES).map_or((0.0, 0.0), |b| (b.1, b.2));
            let mut fft = vec![Complex32::new(0.0, 0.0); T_U];
            // (a transmitter's four blocks have one phase)
            let phases: Vec<f32> = codes.iter().map(|_| (tau as f64 * uniform()) as f32).collect();
            for (j, k0) in [-768i32, -384, 1, 385].into_iter().enumerate() {
                let bin0 = [T_U - 768, T_U - 384, 1, 385][j];
                for bin in bin0..bin0 + 384 {
                    let lift = if ((bin - bin0) as f32) < share * 384.0 { 1.0 + extra as f64 } else { 1.0 };
                    let (r, ph) = ((-uniform().ln() * lift).sqrt() as f32, (tau as f64 * uniform()) as f32);
                    fft[bin] = Complex32::from_polar(r, ph);
                }
                for (&(main, sub, power), frame) in codes.iter().zip(&phases).filter(|_| f % 2 == 0) {
                    for b in (0..8).filter(|b| tii_pattern(main) & (0x80 >> b) != 0) {
                        let i = sub + 24 * b;
                        let k = k0 + 2 * i as i32;
                        let phase = prs_phase_quadrant(k) as f32 * std::f32::consts::FRAC_PI_2;
                        fft[bin0 + 2 * i] += Complex32::from_polar(power.sqrt(), frame + phase);
                        fft[bin0 + 2 * i + 1] += Complex32::from_polar(power.sqrt(), frame + phase);
                    }
                }
            }
            if let Some(c) = dec.push(&fft) {
                out.push(c);
            }
        }
        out
    }

    /// A code power over unit noise found by the full window, not by 16 frames.
    const WEAK: f32 = 0.2;

    fn has(codes: &[TiiCode], main: u8, sub: u8) -> bool {
        codes.iter().any(|c| c.main == main && c.sub == sub)
    }

    /// Results come every 16 frames: a code too weak for the first one comes out
    /// once the window is full and nothing but its transmitter makes it.
    #[test]
    fn a_weak_code_comes_out_of_the_longer_window() {
        let frames = WINDOW + 128;
        let results = codes_results(&[(37, 6, WEAK)], frames);
        assert_eq!(results.len(), frames / 16);
        assert!(!has(&results[0], 37, 6), "16 frames: {:?}", results[0]);
        assert!(has(results.last().unwrap(), 37, 6), "full window: {:?}", results.last());
    }

    /// A code too weak for the window comes out of the long one, staying on
    /// the multiplex long enough.
    #[test]
    fn a_weaker_code_comes_out_of_the_long_window() {
        let results = codes_results(&[(37, 6, 0.15)], WINDOW * LONG);
        assert!(!has(&results[WINDOW / 16], 37, 6), "one window: {:?}", results[WINDOW / 16]);
        assert!(has(results.last().unwrap(), 37, 6), "the long window: {:?}", results.last());
    }

    /// A weak code of a pattern found already (another transmitter of the
    /// network) comes out at the lower thresholds of the second pass; one as
    /// weak of a pattern not found stays out.
    #[test]
    fn a_weak_code_of_a_known_pattern_comes_out() {
        let dec = TiiDecoder::new();
        let mut mags = vec![1.0f32; PAIRS];
        for (main, sub) in [(6u8, 2usize), (45, 10)] {
            for b in (0..8).filter(|b| tii_pattern(main) & (0x80 >> b) != 0) {
                mags[sub + 24 * b] = 2.5;
            }
        }
        let flat = [(1.0, 1.0); PAIRS];
        assert!(dec.detect(&mags, &even(&mags), &real(&mags), 1.0, &flat, 0.0, false, &mut Vec::new()).is_empty(), "under the first pass");
        let found: Vec<(u8, u8)> = dec
            .detect_known(&mags, &even(&mags), &real(&mags), &[6], 1.0, &flat, 0.0, &mut Vec::new())
            .iter()
            .map(|c| (c.main, c.sub))
            .collect();
        assert_eq!(found, vec![(6, 2)]);
    }

    /// A gain change throws the window away and leaves a few frames out.
    #[test]
    fn a_gain_change_starts_the_window_again() {
        let frame = vec![Complex32::new(1.0, 0.0); T_U];
        let mut dec = TiiDecoder::new();
        for _ in 0..SETTLE_FRAMES + 40 {
            dec.push(&frame);
        }
        assert_eq!(dec.past.len(), 2);
        dec.gain_changed();
        assert!(dec.past.is_empty() && dec.frames == 0);
        for i in 0..GAIN_SETTLE + dec.integration - 1 {
            assert!(dec.push(&frame).is_none(), "a result at frame {i}");
        }
        assert!(dec.push(&frame).is_some());
    }

    /// After a gain change no result comes out empty: the codes of the
    /// result before confirm the first one after it.
    #[test]
    fn a_gain_change_leaves_no_empty_result() {
        let results = codes_results_with(&[(4, 5, 4.0)], 128, &[64, 100]);
        assert!(results.len() >= 6);
        for (i, r) in results.iter().enumerate().skip(1) {
            assert!(has(r, 4, 5), "result {i}: {r:?}");
        }
    }

    /// One null symbol of the code parity with a burst of noise over all the
    /// carriers (on air: seven made-up codes for a whole window): no code of
    /// no transmitter in any result, the real one in all of them.
    #[test]
    fn a_burst_in_one_null_symbol_makes_no_codes() {
        let results = codes_results_bursts(&[(4, 5, 4.0)], WINDOW + 128, &[], &[(100, 40.0, 1.0)], BURST);
        assert!(results.iter().flatten().all(|c| (c.main, c.sub) == (4, 5)), "{results:?}");
        for (i, r) in results.iter().enumerate().skip(1) {
            assert!(has(r, 4, 5), "result {i}: {r:?}");
        }
    }

    /// A burst on part of the band (the median noise does not see it) is
    /// left out by its power.
    #[test]
    fn a_burst_on_part_of_the_band_is_left_out() {
        let frame = |burst: bool| -> Vec<Complex32> {
            (0..T_U).map(|k| Complex32::new(if burst && (k % 384) < 150 { 30.0 } else { 1.0 }, 0.0)).collect()
        };
        let mut dec = TiiDecoder::new();
        for f in 0..SETTLE_FRAMES + 80 {
            dec.push(&frame(f == SETTLE_FRAMES + 50));
        }
        assert_eq!(dec.bursts, 1);
    }

    /// A stretch with ten times the noise (interference coming and going)
    /// counts as little as it is worth: a weak code stays in the results.
    #[test]
    fn a_noisier_stretch_counts_less() {
        let noisy: Vec<(usize, f32, f32)> = (40..140).map(|f| (f, 9.0, 1.0)).collect();
        let results = codes_results_bursts(&[(37, 6, 0.5)], WINDOW + 160, &[], &noisy, BURST);
        let later = &results[results.len() - 8..];
        assert!(later.iter().all(|r| has(r, 37, 6)), "{later:?}");
    }

    /// A power that stays up (a stronger signal, a gain step under the ones
    /// the server tells) is let in again after a few frames.
    #[test]
    fn a_power_that_stays_up_is_let_in_again() {
        let frame = |p: f32| vec![Complex32::new(p.sqrt(), 0.0); T_U];
        let mut dec = TiiDecoder::new();
        for _ in 0..SETTLE_FRAMES + 40 {
            dec.push(&frame(1.0));
        }
        assert_eq!(dec.bursts, 0);
        for _ in 0..200 {
            dec.push(&frame(9.0));
        }
        assert!(dec.bursts > 0 && dec.bursts <= RECENT as u64 + 2, "left out {}", dec.bursts);
    }

    /// Groups of a code's pattern strong enough, but each of another phase (as
    /// noise has them): no code; the same groups of one phase: the code.
    #[test]
    fn groups_out_of_phase_make_no_code() {
        let dec = TiiDecoder::new();
        let mut mags = vec![1.0f32; PAIRS];
        let groups: Vec<usize> = (0..8).filter(|b| tii_pattern(23) & (0x80 >> b) != 0).collect();
        for &b in &groups {
            mags[9 + 24 * b] = 6.0;
        }
        let flat = [(1.0, 1.0); PAIRS];
        let found = |pc: &[Complex32]| -> Vec<(u8, u8)> {
            dec.detect(&mags, &even(&mags), pc, 1.0, &flat, 0.0, false, &mut Vec::new()).iter().map(|c| (c.main, c.sub)).collect()
        };
        assert_eq!(found(&real(&mags)), vec![(23, 9)]);
        let mut turned = real(&mags);
        for (q, &b) in groups.iter().enumerate() {
            turned[9 + 24 * b] *= Complex32::from_polar(1.0, q as f32 * std::f32::consts::FRAC_PI_2);
        }
        assert!(found(&turned).is_empty());
    }

    /// Two transmitters on one comb a radian apart in phase: both codes; the
    /// same two of one phase and level: neither (any split fits as well).
    #[test]
    fn two_codes_on_one_comb_told_apart_by_phase() {
        let dec = TiiDecoder::new();
        let flat = [(1.0, 1.0); PAIRS];
        let pair = |turn: f32| -> Vec<(u8, u8)> {
            let mut pc = vec![Complex32::new(1.0, 0.0); PAIRS];
            for (main, phase) in [(30u8, 0.0f32), (41, turn)] {
                for b in (0..8).filter(|b| tii_pattern(main) & (0x80 >> b) != 0) {
                    pc[9 + 24 * b] += Complex32::from_polar(8.0, phase);
                }
            }
            let mags: Vec<f32> = pc.iter().map(|c| c.norm()).collect();
            assert!(
                dec.detect(&mags, &even(&mags), &pc, 1.0, &flat, 0.0, false, &mut Vec::new()).is_empty(),
                "one code of the two passed alone"
            );
            dec.detect_pair(&mags, &even(&mags), &pc, 1.0, 0).iter().flatten().map(|c| (c.main, c.sub)).collect()
        };
        assert_eq!(pair(1.0), vec![(30, 9), (41, 9)]);
        assert!(pair(0.0).is_empty());
    }

    /// Two transmitters of one comb at the same level: no code of a third
    /// pattern made of their groups.
    #[test]
    fn two_codes_of_one_comb_make_no_third() {
        let results = codes_results(&[(23, 4, 3.0), (30, 9, 1.0), (41, 9, 1.0)], WINDOW);
        for r in &results {
            assert!(r.iter().all(|c| c.sub != 9 || c.main == 30 || c.main == 41), "{r:?}");
        }
    }

    /// Codes far under a strong one beside it are its leakage; one as weak
    /// further away stays.
    #[test]
    fn leakage_beside_a_strong_code_is_dropped() {
        let code = |main: u8, sub: u8, strength: f32| TiiCode { main, sub, level_db: 0.0, strength, margin_db: 0.0, snr_db: None };
        let mut codes = vec![
            code(12, 19, 1000.0),
            code(34, 18, 4.0),
            code(22, 21, 4.0),
            code(14, 22, 4.0),
            code(6, 2, 4.0),
            code(12, 17, 50.0),
            code(12, 20, 4.0),
        ];
        drop_leakage(&mut codes);
        let left: Vec<(u8, u8)> = codes.iter().map(|c| (c.main, c.sub)).collect();
        // (12-20: the same network beside it, not its leakage)
        assert_eq!(left, vec![(12, 19), (14, 22), (6, 2), (12, 17), (12, 20)]);
    }

    /// Both ways of giving the second carrier of a pair its phase are found.
    #[test]
    fn a_code_with_either_phase_of_the_second_carrier() {
        for own in [false, true] {
            let codes = code_frames(37, 6, 1.5, own, 32).expect("a result");
            assert_eq!(codes.len(), 1, "own {own}: {codes:?}");
            assert_eq!((codes[0].main, codes[0].sub), (37, 6), "own {own}");
        }
    }

    /// A strong code with a carrier faded and a weak carrier of another
    /// transmitter of its comb in its place: not the code of those four. One
    /// whose carriers differ as much as measured on air stays.
    #[test]
    fn a_weak_carrier_of_another_transmitter_makes_no_code() {
        let mut dec = TiiDecoder::new();
        dec.mode = TiiMode::Sensitive;
        let carriers = |main: u8| (0..8usize).filter(move |b| tii_pattern(main) & (0x80 >> b) != 0);
        let mut mags = vec![1.0f32; PAIRS];
        for b in carriers(9) {
            mags[1 + 24 * b] = 30.0;
        }
        // (code 9 is 0011_0011: its last carrier faded, the first of another)
        mags[1 + 24 * 7] = 1.0;
        mags[1] = 5.0;
        assert!(dec.detect(&mags, &even(&mags), &real(&mags), med(&mags), &[(1.0, 1.0); PAIRS], 0.0, false, &mut Vec::new()).is_empty());
        for (n, b) in carriers(52).enumerate() {
            mags[2 + 24 * b] = [100.0, 290.0, 150.0, 200.0][n];
        }
        let codes: Vec<(u8, u8)> = dec
            .detect(&mags, &even(&mags), &real(&mags), med(&mags), &[(1.0, 1.0); PAIRS], 0.0, false, &mut Vec::new())
            .iter()
            .map(|c| (c.main, c.sub))
            .collect();
        assert_eq!(codes, vec![(52, 2)]);
    }

    /// Block-summed pair products all of one phase (magnitudes as given).
    fn real(mags: &[f32]) -> Vec<Complex32> {
        mags.iter().map(|&m| Complex32::new(m, 0.0)).collect()
    }

    fn med(v: &[f32]) -> f32 {
        let mut s = v.to_vec();
        s.sort_by(|a, b| a.total_cmp(b));
        s[PAIRS / 2]
    }

    /// Pair magnitudes as four blocks of a quarter each.
    fn even(mags: &[f32]) -> Vec<f32> {
        (0..4).flat_map(|_| mags.iter().map(|m| m / 4.0)).collect()
    }

    /// The pairs of a comb from one block each, not the same one (spurs and
    /// interferers of a receiver), or one of them a spur: no code. A code from
    /// one block faded, or the same level over the four blocks: a code.
    #[test]
    fn pairs_from_one_block_each_make_no_code() {
        let dec = TiiDecoder::new();
        let mut mags = vec![1.0f32; PAIRS];
        let carriers: Vec<usize> = (0..8).filter(|b| tii_pattern(1) & (0x80 >> b) != 0).collect();
        for (n, &b) in carriers.iter().enumerate() {
            mags[15 + 24 * b] = if n == 2 { 40.0 } else { 12.0 };
        }
        let found_in = |blocks: &[f32], sym: &[(f32, f32)], spread: f32| -> Vec<(u8, u8)> {
            dec.detect(&mags, blocks, &real(&mags), med(&mags), sym, spread, false, &mut Vec::new())
                .iter()
                .map(|c| (c.main, c.sub))
                .collect()
        };
        let found = |blocks: &[f32]| found_in(blocks, &[(1.0, 1.0); PAIRS], 0.0);
        let with = |weights: &[[f32; 4]]| -> Vec<f32> {
            let mut blocks = even(&mags);
            for (&b, w) in carriers.iter().zip(weights) {
                let i = 15 + 24 * b;
                let sum: f32 = w.iter().sum();
                for j in 0..4 {
                    blocks[j * PAIRS + i] = mags[i] * w[j] / sum;
                }
            }
            blocks
        };
        assert_eq!(found(&even(&mags)), vec![(1, 15)]);
        // a spur in block 1 on one of them
        let spur = [1.0, 1.0, 1.0, 1.0];
        assert!(found(&with(&[spur, spur, [0.5, 40.0, 0.5, 0.5], spur])).is_empty());
        // two from block 0, two from block 1
        let (b0, b1) = ([8.0, 1.0, 1.0, 1.0], [1.0, 8.0, 1.0, 1.0]);
        assert!(found(&with(&[b0, b0, b1, b1])).is_empty());
        // all from block 3 (the others faded)
        let b3 = [1.0, 1.0, 1.0, 12.0];
        assert_eq!(found(&with(&[b3, b3, b3, b3])), vec![(1, 15)]);
        // nothing else lit on the comb: echoes may have most of a pair in any
        // block, a spur has all of it in one
        let mut sym = vec![(0.0f32, 0.0f32); PAIRS];
        carriers.iter().for_each(|&b| sym[15 + 24 * b] = (10.0, 10.0));
        assert_eq!(found_in(&with(&[b0, b0, b1, b1]), &sym, 1.0), vec![(1, 15)]);
        let (s0, s1) = ([30.0, 1.0, 1.0, 1.0], [1.0, 30.0, 1.0, 1.0]);
        assert!(found_in(&with(&[s0, s0, s1, s1]), &sym, 1.0).is_empty());
        // (another group lit as well)
        let dark = (0..8).find(|b| !carriers.contains(b)).unwrap();
        sym[15 + 24 * dark] = (3.0, 3.0);
        assert!(found_in(&with(&[b0, b0, b1, b1]), &sym, 1.0).is_empty());
    }

    /// One strong transmitter whose echoes, as strong as the direct path and up
    /// to 10 us later, fade its pairs apart: told in every such place.
    #[test]
    fn a_code_in_strong_echoes_is_told() {
        let mut seed = 0x2d99_787bu64;
        let mut uniform = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 11) as f64 / (1u64 << 53) as f64).max(1e-12)
        };
        let tau = std::f32::consts::TAU;
        for place in 0..24 {
            let rays: Vec<(f32, f32)> =
                (0..4).map(|i| (if i == 0 { 0.0 } else { 20.0 * uniform() as f32 }, tau * uniform() as f32)).collect();
            let mut dec = TiiDecoder::new();
            let mut told = false;
            for f in 0..SETTLE_FRAMES + 64 {
                let mut fft: Vec<Complex32> =
                    (0..T_U).map(|_| Complex32::from_polar((-uniform().ln()).sqrt() as f32, tau * uniform() as f32)).collect();
                let frame = tau * uniform() as f32;
                for k0 in [-768i32, -384, 1, 385] {
                    for b in (0..8).filter(|b| f % 2 == 0 && tii_pattern(23) & (0x80 >> b) != 0) {
                        for k in [k0 + 2 * (9 + 24 * b), k0 + 2 * (9 + 24 * b) + 1] {
                            let turn = prs_phase_quadrant(k) as f32 * std::f32::consts::FRAC_PI_2;
                            fft[k.rem_euclid(T_U as i32) as usize] += rays
                                .iter()
                                .map(|&(d, p)| Complex32::from_polar(10f32.sqrt(), frame + turn + p - tau * d * k as f32 / T_U as f32))
                                .sum::<Complex32>();
                        }
                    }
                }
                if let Some(codes) = dec.push(&fft) {
                    told = has(&codes, 23, 9);
                    assert!(codes.iter().all(|c| (c.main, c.sub) == (23, 9)), "place {place}: {codes:?}");
                }
            }
            assert!(told, "place {place}");
        }
    }

    /// A code at a known carrier power over noise comes out with its own SNR,
    /// a strong one too (30 dB: no ceiling from its own carriers).
    #[test]
    fn own_snr_of_a_code() {
        let mut seed = 0x1234_5678u64;
        let mut uniform = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 11) as f64 / (1u64 << 53) as f64).max(1e-12)
        };
        for tii_power in [10.0f32, 1000.0] {
            let (main, sub) = (5u8, 3usize);
            let mut dec = TiiDecoder::new();
            let mut codes = None;
            for f in 0..SETTLE_FRAMES + 2 * dec.integration {
                let mut fft = vec![Complex32::new(0.0, 0.0); T_U];
                for k in [T_U - 768, T_U - 384, 1, 385] {
                    for bin in k..k + 384 {
                        // unit noise power per carrier
                        let (r, ph) = ((-uniform().ln()).sqrt() as f32, (2.0 * std::f64::consts::PI * uniform()) as f32);
                        fft[bin] = Complex32::from_polar(r, ph);
                    }
                    for b in (0..8).filter(|b| f % 2 == 0 && tii_pattern(main) & (0x80 >> b) != 0) {
                        let i = sub + 24 * b;
                        let c = Complex32::from_polar(tii_power.sqrt(), (2.0 * std::f64::consts::PI * uniform()) as f32);
                        fft[k + 2 * i] += c;
                        fft[k + 2 * i + 1] += c;
                    }
                }
                codes = dec.push(&fft).or(codes);
            }
            let codes = codes.expect("a result after the integration");
            let c = codes.iter().find(|c| c.main == main && c.sub as usize == sub).expect("the code found");
            // its carriers over the noise, on the data carrier scale
            let want = 10.0 * tii_power.log10() - TII_CARRIER_DB;
            let got = c.snr_db.expect("own SNR");
            assert!((got - want).abs() < 0.7, "own SNR {got:.2} dB, want {want:.2} dB");
        }
    }

    /// A window with one code under the full thresholds: its groups `level`
    /// times the noise, the fifth of the comb `fifth`, their power excess
    /// `power` times the spread, their phases apart by `turn` radians each.
    fn low_window(level: f32, fifth: f32, power: f32, turn: f32) -> (Vec<f32>, Vec<Complex32>, Vec<(f32, f32)>) {
        let (main, comb) = (37u8, 6usize);
        let mut mags = vec![1.0f32; PAIRS];
        let mut pc = real(&mags);
        let mut sym = vec![(0.0f32, 0.0f32); PAIRS];
        for b in 0..8 {
            mags[comb + 24 * b] = fifth;
            pc[comb + 24 * b] = Complex32::new(fifth, 0.0);
        }
        for (n, b) in (0..8usize).filter(|b| tii_pattern(main) & (0x80 >> b) != 0).enumerate() {
            mags[comb + 24 * b] = level;
            pc[comb + 24 * b] = Complex32::from_polar(level, turn * n as f32);
            sym[comb + 24 * b] = (power / 2.0, power / 2.0);
        }
        (mags, pc, sym)
    }

    /// The low tier (sensitive mode): a code at twice the noise, its groups in
    /// one phase and each with power of its own, comes out; not in the
    /// reliable mode, not with the groups' phases apart, not without the
    /// power, not with a fifth group close to it. It is not a code of the full
    /// thresholds.
    #[test]
    fn a_code_under_the_full_thresholds_comes_out_of_the_low_tier() {
        let found = |mode: TiiMode, (mags, pc, sym): (Vec<f32>, Vec<Complex32>, Vec<(f32, f32)>)| {
            let mut dec = TiiDecoder::new();
            dec.mode = mode;
            let mut full = Vec::new();
            let codes: Vec<(u8, u8)> = dec
                .detect(&mags, &even(&mags), &pc, 1.0, &sym, 1.0, comb_background(&pc) >= POWER_BACKGROUND, &mut full)
                .iter()
                .map(|c| (c.main, c.sub))
                .collect();
            (codes, full)
        };
        let (codes, full) = found(TiiMode::Sensitive, low_window(2.0, 0.9, 2.0, 0.0));
        assert_eq!(codes, vec![(37, 6)]);
        assert!(full.is_empty(), "found at the full thresholds: {full:?}");
        assert!(found(TiiMode::Reliable, low_window(2.0, 0.9, 2.0, 0.0)).0.is_empty(), "reliable mode");
        assert!(found(TiiMode::Sensitive, low_window(2.0, 0.9, 2.0, 0.3)).0.is_empty(), "phases apart");
        assert!(found(TiiMode::Sensitive, low_window(2.0, 0.9, 0.5, 0.0)).0.is_empty(), "no power of its own");
        assert!(found(TiiMode::Sensitive, low_window(2.0, 1.2, 2.0, 0.0)).0.is_empty(), "a fifth group close");
        assert!(found(TiiMode::Sensitive, low_window(1.3, 0.5, 2.0, 0.0)).0.is_empty(), "under the low tier");
        let (codes, full) = found(TiiMode::Sensitive, low_window(4.0, 0.9, 2.0, 0.0));
        assert_eq!((codes, full), (vec![(37, 6)], vec![(37, 6)]), "a code of the full thresholds");
    }

    /// Copies of a strong code by the low tier (its pairs moved, or mirrored
    /// and moved) go; a code of its own, a copy only 10 dB under it and a
    /// code of the full thresholds stay.
    #[test]
    fn copies_of_a_strong_code_by_the_low_tier_are_left_out() {
        let code = |main: u8, sub: u8, strength: f32| TiiCode { main, sub, level_db: 0.0, strength, margin_db: 0.0, snr_db: None };
        let mirror = pattern_to_main(tii_pattern(37).reverse_bits()).unwrap();
        let mut codes = vec![
            code(37, 6, 1000.0),
            code(mirror, 17, 2.0),
            code(mirror, 16, 2.0),
            code(37, 9, 2.0),
            code(22, 18, 2.0),
            code(37, 14, 200.0),
            code(37, 7, 2.0),
        ];
        drop_copies(&mut codes, &[(37, 6), (37, 7)]);
        let left: Vec<(u8, u8)> = codes.iter().map(|c| (c.main, c.sub)).collect();
        assert_eq!(left, vec![(37, 6), (22, 18), (37, 14), (37, 7)]);
    }

    /// A comb with a background in one phase in all its groups (a local
    /// transmitter) and a code at `level` times the noise in another phase
    /// (`phase` radians), its groups with power of their own `power`.
    fn background_window(level: f32, phase: f32, power: f32) -> (Vec<f32>, Vec<Complex32>, Vec<(f32, f32)>) {
        let (main, comb) = (1u8, 7usize);
        let mags = vec![1.0f32; PAIRS];
        let mut pc = real(&mags);
        let mut sym = vec![(0.0f32, 0.0f32); PAIRS];
        for b in (0..8usize).filter(|b| tii_pattern(main) & (0x80 >> b) != 0) {
            pc[comb + 24 * b] += Complex32::from_polar(level, phase);
            sym[comb + 24 * b] = (power / 2.0, power / 2.0);
        }
        let mags = pc.iter().map(|z| z.norm()).collect();
        (mags, pc, sym)
    }

    /// The power tier: a code at the noise under a background in one phase
    /// comes out; not one in the background's own phase (nothing left when
    /// the background is taken off), not without power of its own, not in the
    /// reliable mode.
    #[test]
    fn a_code_under_a_background_comes_out_of_the_power_tier() {
        let found = |mode: TiiMode, (mags, pc, sym): (Vec<f32>, Vec<Complex32>, Vec<(f32, f32)>)| {
            let mut dec = TiiDecoder::new();
            dec.mode = mode;
            let mut full = Vec::new();
            let codes: Vec<(u8, u8)> = dec
                .detect(&mags, &even(&mags), &pc, 1.0, &sym, 1.0, comb_background(&pc) >= POWER_BACKGROUND, &mut full)
                .iter()
                .map(|c| (c.main, c.sub))
                .collect();
            (codes, full)
        };
        // (its groups' magnitudes under the noise: no other tier takes it)
        let w = background_window(1.3, 2.6, 2.0);
        assert!(w.0[7 + 24 * 3] < 1.0, "magnitude {}", w.0[7 + 24 * 3]);
        let (codes, full) = found(TiiMode::Sensitive, w);
        assert_eq!(codes, vec![(1, 7)]);
        assert!(full.is_empty(), "found at the full thresholds: {full:?}");
        assert!(found(TiiMode::Sensitive, background_window(0.3, 0.0, 2.0)).0.is_empty(), "the background's own phase");
        assert!(found(TiiMode::Sensitive, background_window(1.3, 2.6, 0.4)).0.is_empty(), "no power of its own");
        assert!(found(TiiMode::Reliable, background_window(1.3, 2.6, 2.0)).0.is_empty(), "reliable mode");
        // the same comb with the other combs holding noise in all phases: no
        // background to take off, no code
        let (_, mut pc, sym) = background_window(1.3, 2.6, 2.0);
        for (i, z) in pc.iter_mut().enumerate().filter(|(i, _)| i % 24 != 7) {
            *z = Complex32::from_polar(1.0, i as f32 * 2.399);
        }
        let mags: Vec<f32> = pc.iter().map(|z| z.norm()).collect();
        assert!(comb_background(&pc) < POWER_BACKGROUND, "background {}", comb_background(&pc));
        assert!(found(TiiMode::Sensitive, (mags, pc, sym)).0.is_empty(), "no comb background");
    }

    /// A strong code over the noise for many results: nothing else, at any
    /// moment (the low tier finds no code in noise).
    #[test]
    fn noise_makes_no_code_of_the_low_tier() {
        for result in codes_results(&[(37, 6, 4.0)], WINDOW * LONG * 2) {
            for c in &result {
                assert_eq!((c.main, c.sub), (37, 6), "{result:?}");
            }
        }
    }
}
