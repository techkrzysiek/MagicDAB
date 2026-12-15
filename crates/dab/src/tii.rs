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
            acc: vec![Complex32::new(0.0, 0.0); 4 * PAIRS],
            acc_own: vec![Complex32::new(0.0, 0.0); 4 * PAIRS],
            turn,
            pair_power: vec![0.0; PAIRS],
            null_power: 0.0,
            frames: 0,
            settle: SETTLE_FRAMES,
            // 64 frames (~6.1 s) rather than 16: the noise median of the
            // pair magnitudes falls with the square root of the frames, so
            // weak TII codes that sit at the noise at 16 frames come out.
            // Measured on 7B (hr Radio, tropo, 2026-12-15): 6-18 and 6-15
            // never passed at 16 frames; with 64 frames and the thresholds
            // below, 6-2 and 6-20 were found in a recording where 16 frames
            // found nothing. (Results now come every 64 frames instead of 16.)
            integration: 64,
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
        for (j, &k) in STARTS.iter().enumerate() {
            for i in 0..PAIRS {
                let (a, b) = (null_fft[k + 2 * i], null_fft[k + 2 * i + 1]);
                let p = a * b.conj();
                self.acc[j * PAIRS + i] += p;
                self.acc_own[j * PAIRS + i] += p * self.turn[j * PAIRS + i];
                self.pair_power[i] += (a.norm_sqr() + b.norm_sqr()) as f64;
            }
        }
        // (the four blocks are the 1536 active carriers)
        let pw: f64 = STARTS.iter().flat_map(|&k| null_fft[k..k + 384].iter()).map(|c| c.norm_sqr() as f64).sum();
        self.null_power += pw / (4.0 * 384.0);
        self.frames += 1;
        if self.frames < self.integration {
            return None;
        }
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
        self.reset();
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
        // Sensitive is the mode for weak DX: AbracaDABra's sensitive detector
        // showed 6-18 and 6-20 at -8/-10 dB below 6-2; their fourth carrier
        // sat at the noise median (about 1.5x) and never passed 4x. With 64
        // frames, 2.0/1.3 found 6-2 and 6-20 in a 30 s recording (7B, about
        // 0 dB SNR) where 16 frames / 4.0 found nothing; 6-18 and 6-15 were
        // still not found in that weak recording. Lower (1.5/1.2) let noise
        // codes through (45-2, 11-20, ...), so the sensitive threshold is
        // 2.0; reliable (8.0/3.0) is unchanged.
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
        codes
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
