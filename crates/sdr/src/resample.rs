//! Sample rate conversion to 2.048 MS/s, for receivers that cannot run at it
//! (an Airspy: 3, 6 or 10 MS/s, or 2.5 MS/s): a polyphase FIR at the exact
//! ratio of the two rates (from 3 MS/s: up 256, down 375), so the DAB clock
//! stays exact.
//!
//! The filter keeps the DAB block (±768 kHz) flat and takes 80 dB off all
//! that would fold into it. Going down to 2.048 MS/s, what lies above
//! 2.048 MHz - 768 kHz = 1.28 MHz folds into the block (a neighbouring
//! multiplex starts 944 kHz from the centre); what lies between 1.024 and
//! 1.28 MHz folds next to it, where the decoder does not look.

use num_complex::Complex32;

/// Half the DAB block (1.536 MHz wide).
const PASS_HZ: f64 = 768_000.0;
/// What is left of anything that would fold into the block.
const STOP_DB: f64 = 80.0;
/// The most phases (filter size, and the time to design it) taken.
const MAX_PHASES: usize = 4096;

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// Up and down factors from `rate_in` to `rate_out`.
fn factors(rate_in: u32, rate_out: u32) -> (usize, usize) {
    let g = gcd(rate_in as u64, rate_out as u64).max(1);
    ((rate_out as u64 / g) as usize, (rate_in as u64 / g) as usize)
}

/// Whether a rate converts to `rate_out` here: wide enough for the DAB
/// block and a ratio of a sane size.
pub fn can_convert(rate_in: u32, rate_out: u32) -> bool {
    rate_in > 0 && rate_out > 0 && rate_in.min(rate_out) as f64 > 2.0 * PASS_HZ && factors(rate_in, rate_out).0 <= MAX_PHASES
}

/// Modified Bessel function of the first kind, order 0 (the Kaiser window).
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    let half = x / 2.0;
    loop {
        term *= (half / k) * (half / k);
        sum += term;
        if term < sum * 1e-14 {
            return sum;
        }
        k += 1.0;
    }
}

pub struct Resampler {
    up: usize,
    down: usize,
    /// Taps per phase (a multiple of 4).
    taps: usize,
    /// Phase after phase, each one reversed (oldest sample first) and each
    /// tap twice (for the I and the Q of a sample, `dot`).
    bank: Vec<f32>,
    /// Input kept for the next outputs (the oldest `taps - 1` and what is not used yet).
    hist: Vec<Complex32>,
    /// Where the next output is: the first input sample it takes (in
    /// `hist`) and the phase (in 1/`up` input samples past it).
    at: usize,
    phase: usize,
    out: Vec<Complex32>,
}

impl Resampler {
    /// From `rate_in` to `rate_out` (Hz); None for a rate `can_convert` refuses.
    pub fn new(rate_in: u32, rate_out: u32) -> Option<Self> {
        if !can_convert(rate_in, rate_out) {
            return None;
        }
        let (up, down) = factors(rate_in, rate_out);
        let narrow = rate_in.min(rate_out) as f64;
        let stop = narrow - PASS_HZ;
        // Kaiser's estimate of the length for the transition PASS..stop
        let width = 2.0 * std::f64::consts::PI * (stop - PASS_HZ) / rate_in as f64;
        let per_phase = ((STOP_DB - 8.0) / (2.285 * width)).ceil() as usize;
        let taps = per_phase.max(8).div_ceil(4) * 4;
        let n = taps * up;
        // cutoff halfway through the transition, at the rate of the upsampled signal
        let fc = (PASS_HZ + stop) / 2.0 / (rate_in as f64 * up as f64);
        let beta = 0.1102 * (STOP_DB - 8.7);
        let norm = bessel_i0(beta);
        let mid = (n - 1) as f64 / 2.0;
        let mut h: Vec<f64> = (0..n)
            .map(|q| {
                let m = q as f64 - mid;
                let sinc = if m == 0.0 { 2.0 * fc } else { (2.0 * std::f64::consts::PI * fc * m).sin() / (std::f64::consts::PI * m) };
                let r = if n > 1 { 2.0 * q as f64 / (n - 1) as f64 - 1.0 } else { 0.0 };
                sinc * bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / norm
            })
            .collect();
        // a gain of 1 (each phase sums to about 1)
        let sum: f64 = h.iter().sum();
        for v in &mut h {
            *v *= up as f64 / sum;
        }
        let mut bank = vec![0f32; 2 * n];
        for p in 0..up {
            for j in 0..taps {
                let c = h[p + (taps - 1 - j) * up] as f32;
                bank[2 * (p * taps + j)] = c;
                bank[2 * (p * taps + j) + 1] = c;
            }
        }
        Some(Resampler { up, down, taps, bank, hist: vec![Complex32::new(0.0, 0.0); taps - 1], at: 0, phase: 0, out: Vec::new() })
    }

    /// The up and down factors.
    pub fn ratio(&self) -> (usize, usize) {
        (self.up, self.down)
    }

    /// Taps per output sample.
    pub fn taps(&self) -> usize {
        self.taps
    }

    /// The output for the next input (any length; the rest carries over).
    pub fn process(&mut self, input: &[Complex32]) -> &[Complex32] {
        self.hist.extend_from_slice(input);
        self.out.clear();
        self.out.reserve(input.len() * self.up / self.down + 2);
        let (up, taps) = (self.up, self.taps);
        // (one output on: `down` phases, as whole samples and the rest, no
        // division per sample)
        let (step, rest) = (self.down / up, self.down % up);
        let (mut i, mut p) = (self.at, self.phase);
        let (hist, bank, out) = (&self.hist, &self.bank, &mut self.out);
        while i + taps <= hist.len() {
            out.push(dot(&hist[i..i + taps], &bank[2 * p * taps..2 * (p + 1) * taps]));
            i += step;
            p += rest;
            if p >= up {
                p -= up;
                i += 1;
            }
        }
        let used = i.min(self.hist.len());
        self.hist.drain(..used);
        (self.at, self.phase) = (i - used, p);
        &self.out
    }
}

/// The samples as they lie in memory (I, Q, I, Q...) times the taps given
/// twice each: eight sums side by side, I in the even ones, Q in the odd
/// ones (the compiler keeps them in vector registers).
fn dot(x: &[Complex32], c: &[f32]) -> Complex32 {
    // (Complex32 is #[repr(C)]: re, im)
    let x = unsafe { std::slice::from_raw_parts(x.as_ptr() as *const f32, 2 * x.len()) };
    let mut acc = [0f32; 8];
    for (xs, cs) in x.chunks_exact(8).zip(c.chunks_exact(8)) {
        for k in 0..8 {
            acc[k] += xs[k] * cs[k];
        }
    }
    Complex32::new((acc[0] + acc[2]) + (acc[4] + acc[6]), (acc[1] + acc[3]) + (acc[5] + acc[7]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    const OUT: u32 = 2_048_000;

    fn tone(rate: u32, hz: f64, n: usize) -> Vec<Complex32> {
        (0..n)
            .map(|i| {
                let a = 2.0 * PI * hz * i as f64 / rate as f64;
                Complex32::new(a.cos() as f32, a.sin() as f32)
            })
            .collect()
    }

    /// Level of `hz` in the output (dB) and what is left besides it (dB).
    fn measure(rate: u32, hz: f64) -> (f64, f64) {
        let mut r = Resampler::new(rate, OUT).unwrap();
        let y = r.process(&tone(rate, hz, 120_000)).to_vec();
        // (past the filter's start)
        let y = &y[2 * r.taps()..];
        let k = 2.0 * PI * hz / OUT as f64;
        let (mut c, mut total) = (num_complex::Complex64::new(0.0, 0.0), 0.0);
        for (i, s) in y.iter().enumerate() {
            let s = num_complex::Complex64::new(s.re as f64, s.im as f64);
            c += s * num_complex::Complex64::from_polar(1.0, -k * i as f64);
            total += s.norm_sqr();
        }
        c /= y.len() as f64;
        let level = c.norm_sqr();
        let rest = (total / y.len() as f64 - level).max(1e-30);
        (10.0 * level.log10(), 10.0 * rest.log10())
    }

    #[test]
    fn the_ratio_is_exact() {
        let ratio = |rate| Resampler::new(rate, OUT).unwrap().ratio();
        assert_eq!(ratio(3_000_000), (256, 375));
        assert_eq!(ratio(6_000_000), (128, 375));
        assert_eq!(ratio(2_500_000), (512, 625));
        assert_eq!(ratio(10_000_000), (128, 625));
    }

    #[test]
    fn rates_too_narrow_or_odd_are_refused() {
        assert!(Resampler::new(1_000_000, OUT).is_none());
        assert!(Resampler::new(1_536_000, OUT).is_none());
        // (a ratio of 2048/2049001 would need 2 million phases)
        assert!(Resampler::new(2_049_001, OUT).is_none());
        assert!(Resampler::new(0, OUT).is_none());
    }

    #[test]
    fn the_dab_block_comes_through_flat_and_clean() {
        for rate in [2_500_000, 3_000_000, 6_000_000, 10_000_000] {
            for hz in [0.0, 300_000.0, -500_000.0, 750_000.0, -760_000.0] {
                let (level, rest) = measure(rate, hz);
                assert!(level.abs() < 0.02, "{rate} {hz}: {level:.3} dB");
                assert!(rest < -70.0, "{rate} {hz}: rest {rest:.1} dB");
            }
        }
    }

    #[test]
    fn what_would_fold_into_the_block_is_80_db_down() {
        for rate in [2_500_000, 3_000_000, 6_000_000, 10_000_000] {
            let top = (rate as f64 / 2.0 - 1000.0).min(3_000_000.0);
            let mut hz = 1_290_000.0;
            while hz < top {
                for f in [hz, -hz] {
                    let mut r = Resampler::new(rate, OUT).unwrap();
                    let y = r.process(&tone(rate, f, 60_000)).to_vec();
                    let y = &y[2 * r.taps()..];
                    let power = y.iter().map(|s| s.norm_sqr() as f64).sum::<f64>() / y.len() as f64;
                    let db = 10.0 * power.max(1e-30).log10();
                    assert!(db < -78.0, "{rate}: {f} Hz comes through at {db:.1} dB");
                }
                hz += 97_000.0;
            }
        }
    }

    #[test]
    fn pieces_of_any_size_give_the_same_samples() {
        let input: Vec<Complex32> = (0..50_000)
            .map(|i| {
                let x = (i as f32 * 0.7311).sin() + (i as f32 * 0.0137).cos();
                Complex32::new(x, (i as f32 * 1.917).sin())
            })
            .collect();
        let mut whole = Resampler::new(3_000_000, OUT).unwrap();
        let all = whole.process(&input).to_vec();
        let mut pieces = Resampler::new(3_000_000, OUT).unwrap();
        let mut got = Vec::new();
        let mut at = 0;
        for size in [1, 7, 375, 376, 4096, 13, 32768].iter().cycle() {
            if at >= input.len() {
                break;
            }
            let end = (at + size).min(input.len());
            got.extend_from_slice(pieces.process(&input[at..end]));
            at = end;
        }
        assert_eq!(got, all);
        // 50 000 samples at 3 MS/s: 34 133 at 2.048 MS/s (less the filter's start)
        assert!(all.len() > 34_100 && all.len() <= 34_134, "{}", all.len());
    }
}
