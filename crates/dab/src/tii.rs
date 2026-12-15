//! Transmitter Identification Information decoding from the null symbol
//! (EN 300 401 clause 14.8, transmission mode I).
//!
//! The TII signal consists of carrier pairs; both carriers of a pair carry the
//! same phase, so X[k] * conj(X[k+1]) accumulates coherently while noise does
//! not. The four 384 carrier blocks repeat the same comb/pattern and are summed.
//! Results are integrated over several frames before detection.
//!
//! Some transmitters give the second carrier of a pair the phase of the phase
//! reference symbol on that carrier instead of the first one's: their products
//! turn by 0, 90 or 180 degrees from block to block and cancel in the sum
//! (a recording with eight or more transmitters: none found, each block alone
//! 10 to 12 dB over the noise). The products are summed both ways, and each
//! comb takes the way it comes out stronger.

use crate::consts::{prs_phase_quadrant, T_U};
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

pub struct TiiDecoder {
    /// Summed pair products, per block and pair (block * PAIRS + pair).
    acc: Vec<Complex32>,
    /// The same with the phase reference difference of each pair taken out
    /// (the second carrier with a phase of its own).
    acc_own: Vec<Complex32>,
    /// That difference, per block and pair (block * PAIRS + pair).
    turn: Vec<Complex32>,
    /// Summed power of each pair (both carriers, the four blocks).
    pair_power: Vec<f64>,
    /// Summed mean carrier power of the null symbols (the active carriers).
    null_power: f64,
    frames: usize,
    /// Frames still to leave out (`SETTLE_FRAMES` after a restart).
    settle: usize,
    pub integration: usize,
    /// Frames between results (the window slides after it is full).
    pub step: usize,
    since_result: usize,
    /// Per-frame contributions of the current window (for the sliding sum).
    history: VecDeque<FrameAcc>,
    /// The TII codes the transmitter list has for the ensemble tuned now
    /// ((main, sub)); empty: no list. The prior detection uses them.
    allowed: Vec<(u8, u8)>,
    pub mode: TiiMode,
    /// Last integrated pair magnitudes (192 values), for the spectrum plot.
    pub last_pairs: Vec<f32>,
}

/// The pair products and powers of one null symbol, kept for the sliding window.
struct FrameAcc {
    acc: Vec<Complex32>,
    acc_own: Vec<Complex32>,
    pair_power: Vec<f32>,
    null_power: f32,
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
            acc: vec![Complex32::new(0.0, 0.0); 4 * PAIRS],
            acc_own: vec![Complex32::new(0.0, 0.0); 4 * PAIRS],
            turn,
            pair_power: vec![0.0; PAIRS],
            null_power: 0.0,
            frames: 0,
            settle: SETTLE_FRAMES,
            // 256 frames (~24.6 s) of history, a result every 64 frames: the
            // first at 64 frames (as before), then at 128, 192 and full at
            // 256; after that the window slides every 64 frames. The noise
            // median falls with the square root of the window, so weak TII
            // codes that sit at the noise at 64 frames come out (measured on
            // 7B: 6-2 2/8 with 64 non-overlapping, 6/8 with the sliding 256).
            integration: 256,
            step: 64,
            since_result: 0,
            history: VecDeque::with_capacity(256),
            allowed: Vec::new(),
            mode: TiiMode::Sensitive,
            last_pairs: vec![0.0; PAIRS],
        }
    }

    pub fn reset(&mut self) {
        self.acc.iter_mut().for_each(|c| *c = Complex32::new(0.0, 0.0));
        self.acc_own.iter_mut().for_each(|c| *c = Complex32::new(0.0, 0.0));
        self.pair_power.iter_mut().for_each(|p| *p = 0.0);
        self.null_power = 0.0;
        self.frames = 0;
        self.since_result = 0;
        self.history.clear();
    }

    /// The TII codes of the tuned ensemble from the transmitter list.
    /// The sensitive mode adds a matched detection over their patterns; the
    /// normal top-4 detection stays for codes the list does not know.
    pub fn set_allowed(&mut self, codes: Vec<(u8, u8)>) {
        self.allowed = codes;
    }

    /// Another signal (a retune, synchronisation regained): the frames of the
    /// next moments are left out until the frequency has settled.
    pub fn restart(&mut self) {
        self.reset();
        self.settle = SETTLE_FRAMES;
    }

    /// Feed the FFT of a null symbol; returns detected codes after each integration period.
    pub fn push(&mut self, null_fft: &[Complex32]) -> Option<Vec<TiiCode>> {
        debug_assert_eq!(null_fft.len(), T_U);
        if self.settle > 0 {
            self.settle -= 1;
            return None;
        }
        const STARTS: [usize; 4] = [T_U - 768, T_U - 384, 1, 385];
        let mut frame = FrameAcc {
            acc: vec![Complex32::new(0.0, 0.0); 4 * PAIRS],
            acc_own: vec![Complex32::new(0.0, 0.0); 4 * PAIRS],
            pair_power: vec![0.0f32; PAIRS],
            null_power: 0.0,
        };
        for (j, &k) in STARTS.iter().enumerate() {
            for i in 0..PAIRS {
                let (a, b) = (null_fft[k + 2 * i], null_fft[k + 2 * i + 1]);
                let p = a * b.conj();
                frame.acc[j * PAIRS + i] = p;
                frame.acc_own[j * PAIRS + i] = p * self.turn[j * PAIRS + i];
                frame.pair_power[i] += (a.norm_sqr() + b.norm_sqr()) as f32;
                self.acc[j * PAIRS + i] += p;
                self.acc_own[j * PAIRS + i] += p * self.turn[j * PAIRS + i];
                self.pair_power[i] += (a.norm_sqr() + b.norm_sqr()) as f64;
            }
        }
        // (the four blocks are the 1536 active carriers)
        let pw: f64 = STARTS.iter().flat_map(|&k| null_fft[k..k + 384].iter()).map(|c| c.norm_sqr() as f64).sum();
        frame.null_power = (pw / (4.0 * 384.0)) as f32;
        self.null_power += pw / (4.0 * 384.0);
        self.history.push_back(frame);
        if self.history.len() > self.integration {
            if let Some(old) = self.history.pop_front() {
                for j in 0..4 * PAIRS {
                    self.acc[j] -= old.acc[j];
                    self.acc_own[j] -= old.acc_own[j];
                }
                for i in 0..PAIRS {
                    self.pair_power[i] -= old.pair_power[i] as f64;
                }
                self.null_power -= old.null_power as f64;
            }
        }
        self.frames = self.history.len();
        self.since_result += 1;
        if self.since_result < self.step || self.frames < self.step.min(self.integration) {
            return None;
        }
        self.since_result = 0;
        // magnitude rather than the real part: the absolute phase of a pair depends
        // on the FFT window position inside the null symbol
        let summed =
            |acc: &[Complex32]| -> Vec<f32> { (0..PAIRS).map(|i| (0..4).map(|j| acc[j * PAIRS + i]).sum::<Complex32>().norm()).collect() };
        let (mags, mags_own) = (summed(&self.acc), summed(&self.acc_own));
        let blocks: Vec<f32> = self.acc.iter().map(|c| c.norm()).collect();
        let blocks_own: Vec<f32> = self.acc_own.iter().map(|c| c.norm()).collect();
        self.last_pairs = mags.iter().zip(&mags_own).map(|(a, b)| a.max(*b) / self.frames as f32).collect();
        // (per carrier, averaged over the blocks and frames)
        let n = (8 * self.frames) as f64;
        let carriers: Vec<f32> = self.pair_power.iter().map(|p| (p / n) as f32).collect();
        let null_mean = (self.null_power / self.frames as f64) as f32;
        // (a comb gives one code: the stronger of the two ways)
        let mut codes = self.detect(&mags, &blocks);
        for c in self.detect(&mags_own, &blocks_own) {
            match codes.iter_mut().find(|x| x.sub == c.sub) {
                Some(x) if x.strength >= c.strength => {}
                Some(x) => *x = c,
                None => codes.push(c),
            }
        }
        if let Some(max) = codes.iter().map(|c| c.strength).reduce(f32::max) {
            for c in codes.iter_mut() {
                c.level_db = 10.0 * (c.strength / max).log10();
            }
        }
        codes.sort_by(|a, b| b.strength.total_cmp(&a.strength));
        for c in codes.iter_mut() {
            c.snr_db = own_snr(c.main, c.sub, &carriers, null_mean);
        }
        Some(codes)
    }

    /// `blocks`: the magnitudes of each block (block * PAIRS + pair) that `mags` sums.
    fn detect(&self, mags: &[f32], blocks: &[f32]) -> Vec<TiiCode> {
        // noise: median of all pair magnitudes (most pairs are unused)
        let mut sorted = mags.to_vec();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let noise = sorted[PAIRS / 2].max(1e-12);
        let mut found = self.detect_normal(mags, blocks, noise);
        if self.mode == TiiMode::Sensitive && !self.allowed.is_empty() {
            // A comb the list knows: a top-4 code with another main is the
            // pattern flipped by a weak carrier (or a neighbour's code) and
            // goes; the matched pattern below takes its place.
            found
                .retain(|c| !self.allowed.iter().any(|&(_, s)| s == c.sub) || self.allowed.iter().any(|&(m, s)| m == c.main && s == c.sub));
            for p in self.detect_prior(mags, blocks, noise) {
                match found.iter_mut().find(|x| x.sub == p.sub) {
                    Some(x) if x.strength >= p.strength => {}
                    Some(x) => *x = p,
                    None => found.push(p),
                }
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

    /// Top-4 of the 8 carriers of a comb: the normal detector for strong
    /// codes and for transmitters the list does not know.
    fn detect_normal(&self, mags: &[f32], blocks: &[f32], noise: f32) -> Vec<TiiCode> {
        let (min_ratio, min_gap) = match self.mode {
            TiiMode::Sensitive => (2.0, 1.3),
            TiiMode::Reliable => (8.0, 3.0),
        };
        let mut found = Vec::new();
        for comb in 0..24usize {
            let v: Vec<f32> = (0..8).map(|b| mags[comb + 24 * b]).collect();
            let mut idx: Vec<usize> = (0..8).collect();
            idx.sort_by(|&a, &b| v[b].total_cmp(&v[a]));
            let fourth = v[idx[3]];
            let fifth = v[idx[4]];
            if fourth < min_ratio * noise || fourth < min_gap * fifth.max(noise) || v[idx[0]] > SPREAD * fourth {
                continue;
            }
            // (the block bringing the most of each pair, and its share)
            let shares: Vec<(usize, f32)> = idx[..4]
                .iter()
                .map(|&b| {
                    let m = [0, 1, 2, 3].map(|j| blocks[j * PAIRS + comb + 24 * b]);
                    let (j, top) = m.iter().enumerate().fold((0, 0.0f32), |a, (j, &x)| if x > a.1 { (j, x) } else { a });
                    (j, top / m.iter().sum::<f32>().max(1e-12))
                })
                .collect();
            let apart = shares.iter().any(|a| a.1 > ONE_BLOCK && shares.iter().any(|b| b.1 > ONE_BLOCK && b.0 != a.0));
            if apart || shares.iter().any(|s| s.1 > SPUR) {
                continue;
            }
            let mut pattern = 0u8;
            for &b in &idx[..4] {
                pattern |= 0x80 >> b;
            }
            if let Some(main) = pattern_to_main(pattern) {
                let strength: f32 = idx[..4].iter().map(|&b| v[b]).sum::<f32>() / 4.0;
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
        found
    }

    /// The transmitter list's prior (sensitive mode): for each comb the list
    /// knows, the four carriers of the known pattern are summed (a matched
    /// filter) instead of taking the top 4 of the 8. One carrier below the
    /// noise does not flip the main then. Measured on 7B (hr Radio, tropo,
    /// 2026-12-15): at 1.8x the noise median this found 6-7 (Schluechtern),
    /// 6-18 and 6-23 that the top-4 detector missed; 1.4x also found a dozen
    /// marginal codes (own SNR null or -20 dB), so 1.8x is the threshold.
    fn detect_prior(&self, mags: &[f32], blocks: &[f32], noise: f32) -> Vec<TiiCode> {
        const PRIOR_RATIO: f32 = 1.8;
        let mut by_comb: Vec<Vec<u8>> = vec![Vec::new(); 24];
        for &(main, sub) in &self.allowed {
            if main < 70 && (sub as usize) < 24 {
                by_comb[sub as usize].push(main);
            }
        }
        let mut found = Vec::new();
        for comb in 0..24usize {
            // With more than one main for a comb the matched sum cannot tell
            // them apart: a partial overlap of a strong pattern (3 of its 4
            // carriers) scores high too. On 5C (DR Deutschland, 188 codes
            // over 24 combs) this let codes from Schleswig, Bavaria and
            // Austria through beside the local Lingen ones. Only a comb the
            // list pins to one main uses the prior; the normal top-4
            // detection stays for the others.
            if by_comb[comb].len() != 1 {
                continue;
            }
            let v: Vec<f32> = (0..8).map(|b| mags[comb + 24 * b]).collect();
            let mut best: Option<(u8, f32, [usize; 4])> = None;
            for &main in &by_comb[comb] {
                let pat = tii_pattern(main);
                let mut cs = [0usize; 4];
                let mut n = 0;
                for b in 0..8 {
                    if pat & (0x80 >> b) != 0 && n < 4 {
                        cs[n] = b;
                        n += 1;
                    }
                }
                if n != 4 {
                    continue;
                }
                let strength: f32 = cs.iter().map(|&b| v[b]).sum::<f32>() / 4.0;
                if strength >= PRIOR_RATIO * noise && best.map_or(true, |(_, m, _)| strength > m) {
                    best = Some((main, strength, cs));
                }
            }
            let Some((main, strength, cs)) = best else { continue };
            let shares: Vec<(usize, f32)> = cs
                .iter()
                .map(|&b| {
                    let m = [0, 1, 2, 3].map(|j| blocks[j * PAIRS + comb + 24 * b]);
                    let (j, top) = m.iter().enumerate().fold((0, 0.0f32), |a, (j, &x)| if x > a.1 { (j, x) } else { a });
                    (j, top / m.iter().sum::<f32>().max(1e-12))
                })
                .collect();
            let apart = shares.iter().any(|a| a.1 > ONE_BLOCK && shares.iter().any(|b| b.1 > ONE_BLOCK && b.0 != a.0));
            if apart || shares.iter().any(|s| s.1 > SPUR) {
                continue;
            }
            found.push(TiiCode {
                main,
                sub: comb as u8,
                level_db: 0.0,
                strength,
                margin_db: 10.0 * (strength / noise).log10(),
                snr_db: None,
            });
        }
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

/// A code's pairs repeat in the four blocks; spurs, the LO and narrow
/// interferers of a receiver are each in one. A receiver with such in its null
/// symbol made up codes in a third of its results from a transmitter sending
/// no TII, each pair of them 0.86 to 1.0 of its level from one block, not the
/// same one for all four (2026-11-29). Codes on air (four recordings, eight
/// codes, 369 results): a block fading takes all the pairs of a code alike,
/// never two pairs over 0.5 from different blocks, no pair over 0.88 from one.
/// So: no code with two pairs over `ONE_BLOCK` from different blocks, or one
/// over `SPUR`.
const ONE_BLOCK: f32 = 0.6;
const SPUR: f32 = 0.95;

/// Power of a TII carrier over a data carrier of the same transmitter, in dB.
/// Measured: two recordings of different networks (one transmitter, and one
/// strong with two weak) and one of them with added noise from 20 to 7 dB SNR,
/// against the multiplex SNR: 3.0 to 3.7 dB lower, the same at every level.
pub const TII_CARRIER_DB: f32 = -3.0;

/// A transmitter's own SNR from its TII carriers: their mean power (the pairs
/// of its pattern) less the noise there (the median pair: most pairs are
/// unused), over the mean power of the null symbol. Power rather than the
/// coherent pair sums of the detection: those lose part of the signal where
/// the channel phase drifts, and the loss depends on the channel.
fn own_snr(main: u8, sub: u8, carriers: &[f32], null_mean: f32) -> Option<f32> {
    if null_mean <= 0.0 || sub >= 24 {
        return None;
    }
    let pattern = tii_pattern(main);
    let own: f32 = (0..8).filter(|b| pattern & (0x80 >> b) != 0).map(|b| carriers[sub as usize + 24 * b]).sum::<f32>() / 4.0;
    let mut sorted = carriers.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let carrier = own - sorted[PAIRS / 2];
    if carrier <= 0.0 {
        return None;
    }
    let snr = 10.0 * (carrier / null_mean).log10() - TII_CARRIER_DB;
    Some(snr.clamp(-20.0, 60.0))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    /// the settling and the first step of the sliding window.
    #[test]
    fn frames_after_a_restart_left_out() {
        let fft = vec![Complex32::new(1.0, 0.0); T_U];
        let mut dec = TiiDecoder::new();
        for _ in 0..3 {
            dec.push(&fft);
        }
        dec.restart();
        for i in 0..SETTLE_FRAMES + dec.step - 1 {
            assert!(dec.push(&fft).is_none(), "a result at frame {i}");
        }
        assert!(dec.push(&fft).is_some());
    }

    /// Null symbols with one code over unit noise, its pairs as `own` says:
    /// the second carrier with the phase reference phase of its own carrier,
    /// else with that of the first; a phase of the frame and a delay over all.
    fn code_frames(main: u8, sub: usize, power: f32, own: bool, frames: usize) -> Option<Vec<TiiCode>> {
        code_frames_with(TiiDecoder::new(), main, sub, power, own, frames).0
    }

    fn code_frames_with(
        mut dec: TiiDecoder,
        main: u8,
        sub: usize,
        power: f32,
        own: bool,
        frames: usize,
    ) -> (Option<Vec<TiiCode>>, TiiDecoder) {
        let mut seed = 0x9e37_79b9u64;
        let mut uniform = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 11) as f64 / (1u64 << 53) as f64).max(1e-12)
        };
        let tau = std::f32::consts::TAU;
        let mut codes = None;
        for _ in 0..SETTLE_FRAMES + frames {
            let mut fft = vec![Complex32::new(0.0, 0.0); T_U];
            let frame = (tau as f64 * uniform()) as f32;
            for (j, k0) in [-768i32, -384, 1, 385].into_iter().enumerate() {
                let bin0 = [T_U - 768, T_U - 384, 1, 385][j];
                for bin in bin0..bin0 + 384 {
                    let (r, ph) = ((-uniform().ln()).sqrt() as f32, (tau as f64 * uniform()) as f32);
                    fft[bin] = Complex32::from_polar(r, ph);
                }
                for b in (0..8).filter(|b| tii_pattern(main) & (0x80 >> b) != 0) {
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
        (codes, dec)
    }

    /// Both ways of giving the second carrier of a pair its phase are found.
    #[test]
    fn a_code_with_either_phase_of_the_second_carrier() {
        let integration = TiiDecoder::new().integration;
        for own in [false, true] {
            let codes = code_frames(37, 6, 1.5, own, integration).expect("a result");
            assert_eq!(codes.len(), 1, "own {own}: {codes:?}");
            assert_eq!((codes[0].main, codes[0].sub), (37, 6), "own {own}");
        }
    }

    /// A weak code over the noise is found in the sensitive mode: the
    /// measurement of 7B (2026-12-15) showed these at about the level of the
    /// noise median with 16 frames. 64 frames and the 2.0/1.3 thresholds
    /// find the code that the old 16 frames / 4.0 missed.
    #[test]
    fn a_weak_code_is_found_with_the_sensitive_thresholds() {
        let integration = TiiDecoder::new().integration;
        let codes = code_frames(37, 6, 0.2, false, integration).expect("a result");
        assert!(codes.iter().any(|c| c.main == 37 && c.sub == 6), "{codes:?}");
    }

    /// Noise alone (no transmitter) gives no code in the sensitive mode;
    /// this guards the lower threshold against codes made of noise.
    #[test]
    fn noise_only_gives_no_code_in_sensitive_mode() {
        let integration = TiiDecoder::new().integration;
        let codes = code_frames(0, 0, 0.0, false, integration).expect("a result");
        assert!(codes.is_empty(), "{codes:?}");
    }

    /// A code the transmitter list knows, at a level where the top-4 pattern
    /// is flipped by the noise: the matched prior finds it in its pattern.
    #[test]
    fn the_transmitter_list_finds_a_weak_code_the_top_four_misses() {
        let integration = TiiDecoder::new().integration;
        let mut dec = TiiDecoder::new();
        dec.set_allowed(vec![(37, 6)]);
        let (codes, _) = code_frames_with(dec, 37, 6, 0.05, false, integration);
        let codes = codes.expect("a result");
        assert!(codes.iter().any(|c| c.main == 37 && c.sub == 6), "{codes:?}");
        // the same signal without the list: the top-4 detector does not find it
        let codes = code_frames(37, 6, 0.05, false, integration).expect("a result");
        assert!(codes.iter().all(|c| !(c.main == 37 && c.sub == 6)), "{codes:?}");
    }

    /// Noise only, with the 26 codes of an ensemble in the list: no code.
    #[test]
    fn the_transmitter_list_gives_no_code_for_noise() {
        let integration = TiiDecoder::new().integration;
        let mut dec = TiiDecoder::new();
        let mut allowed: Vec<(u8, u8)> = (0..24).map(|s| (6, s)).collect();
        allowed.extend([(60, 1), (60, 2)]);
        dec.set_allowed(allowed);
        let (codes, _) = code_frames_with(dec, 0, 0, 0.0, false, integration);
        let codes = codes.expect("a result");
        assert!(codes.is_empty(), "{codes:?}");
    }

    /// Two mains for one comb: the matched prior does not guess between them
    /// (a partial overlap of a strong pattern would pass easily); only a comb
    /// the list pins to one main uses the prior.
    #[test]
    fn the_transmitter_list_prior_needs_one_main_per_comb() {
        let integration = TiiDecoder::new().integration;
        let mut dec = TiiDecoder::new();
        dec.set_allowed(vec![(37, 6), (35, 6)]);
        let (codes, _) = code_frames_with(dec, 37, 6, 0.05, false, integration);
        let codes = codes.expect("a result");
        assert!(codes.iter().all(|c| !(c.main == 37 && c.sub == 6)), "{codes:?}");
        let mut dec = TiiDecoder::new();
        dec.set_allowed(vec![(37, 6)]);
        let (codes, _) = code_frames_with(dec, 37, 6, 0.05, false, integration);
        let codes = codes.expect("a result");
        assert!(codes.iter().any(|c| c.main == 37 && c.sub == 6), "{codes:?}");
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
        assert!(dec.detect(&mags, &even(&mags)).is_empty());
        for (n, b) in carriers(52).enumerate() {
            mags[2 + 24 * b] = [100.0, 290.0, 150.0, 200.0][n];
        }
        let codes: Vec<(u8, u8)> = dec.detect(&mags, &even(&mags)).iter().map(|c| (c.main, c.sub)).collect();
        assert_eq!(codes, vec![(52, 2)]);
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
        let found = |blocks: &[f32]| -> Vec<(u8, u8)> { dec.detect(&mags, blocks).iter().map(|c| (c.main, c.sub)).collect() };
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
    }

    /// A code at a known carrier power over noise comes out with its own SNR.
    #[test]
    fn own_snr_of_a_code() {
        let mut seed = 0x1234_5678u64;
        let mut uniform = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 11) as f64 / (1u64 << 53) as f64).max(1e-12)
        };
        let (main, sub, tii_power) = (5u8, 3usize, 10.0f32);
        let mut dec = TiiDecoder::new();
        let mut codes = None;
        for _ in 0..SETTLE_FRAMES + dec.integration {
            let mut fft = vec![Complex32::new(0.0, 0.0); T_U];
            for k in [T_U - 768, T_U - 384, 1, 385] {
                for bin in k..k + 384 {
                    // unit noise power per carrier
                    let (r, ph) = ((-uniform().ln()).sqrt() as f32, (2.0 * std::f64::consts::PI * uniform()) as f32);
                    fft[bin] = Complex32::from_polar(r, ph);
                }
                for b in (0..8).filter(|b| tii_pattern(main) & (0x80 >> b) != 0) {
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
        // its carriers over the null symbol (noise plus the 32 TII carriers), on the data carrier scale
        let null_mean = 1.0 + 32.0 * tii_power / 1536.0;
        let want = 10.0 * (tii_power / null_mean).log10() - TII_CARRIER_DB;
        let got = c.snr_db.expect("own SNR");
        assert!((got - want).abs() < 0.7, "own SNR {got:.2} dB, want {want:.2} dB");
    }
}
