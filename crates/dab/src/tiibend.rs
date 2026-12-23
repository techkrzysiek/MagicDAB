//! What strong TII codes make on the other combs when something bends them.
//!
//! An amplifier near its limit, in the transmitter or in a tuner turned up for the
//! silence of the null symbol, gives its output by the momentary level of the
//! signal. The carriers of a code then make products of themselves: at the
//! distances between them, so on the combs beside their own, with the same groups
//! lit. They look like codes of transmitters: clean, steady, up to 11 dB under the
//! strong one, and nobody sends them.
//!
//! A gain that moves over the symbol (the gain control of a tuner, a gain step, a
//! transmitter not on yet at its start, phase noise, carriers off their bins)
//! does the same, and so does a sample clock that is off.
//!
//! One gain, by the level and by the time, explains all of these together. So the
//! carriers as they were sent and that gain are fitted to one half
//! of the multiplex: what the fit says of the other is what the strong codes
//! make there, and a transmitter's own carriers it cannot know. (With them in the
//! fit it follows them as well: a third of a transmitter's power, and more.)

use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

/// The bend is worked out at this many samples of the null symbol (four times the
/// receiver's: it happens before the filters, and what falls outside of the
/// multiplex must not come back in).
const SAMPLES: usize = 4 * crate::consts::T_U;
/// The levels (over the mean power's) between which the gain goes in straight lines.
const LEVELS: [f32; 9] = [0.0, 0.05, 0.1, 0.2, 0.35, 0.6, 1.0, 1.6, 2.5];
/// Besides them the gain may move over the symbol: by waves of so many periods to
/// both sides, up to half the way to the next group of a comb. Only its amount, not
/// its phase: that makes products to both sides alike. (One side alone is a
/// transmitter: with the main identifier of the strong one, 85 samples off it and
/// one comb beside, its carriers are the other's, moved.)
const WAVES: usize = 24;
/// The phase turns evenly (the carriers off their bins), or each carrier's by its
/// own number (the clock of the samples off).
const TURN: usize = LEVELS.len() + 2 * WAVES;
const CLOCK: usize = TURN + 1;
const GAINS: usize = CLOCK + 1;
/// The carriers to each side of the centre.
const SIDE: i32 = crate::consts::K as i32 / 2;
/// Steps of the fit, and of the solver in each.
const STEPS: usize = 5;
const TURNS: usize = 14;
const DAMP: f32 = 1e-4;

const ZERO: Complex32 = Complex32::new(0.0, 0.0);

/// One look at the null symbols: some of them put together, all carriers of the
/// multiplex. `at` tells where they lie.
pub struct Bend {
    fft: Arc<dyn Fft<f32>>,
    back: Arc<dyn Fft<f32>>,
    /// The bin of each carrier.
    at: Vec<usize>,
}

/// Whether a carrier (its place in the multiplex) is in the half left out of a fit,
/// the lower one (`out` 0) or the upper one (1). Not every other block: the pairs of
/// a code lie 48 carriers apart and those of the upper half one more, so by the
/// halves a transmitter 15 times 43 samples later still differs from what is made.
pub fn left_out(i: usize, out: usize) -> bool {
    i / 768 == out
}

/// The carriers as sent and the gain by their level.
#[derive(Clone)]
pub struct Bent {
    /// Which carriers are the codes', and what was sent on them.
    lit: Vec<usize>,
    sent: Vec<Complex32>,
    gain: [Complex32; GAINS],
}

/// The periods over the symbol of each of the gain's waves, in their order.
fn waves() -> impl Iterator<Item = i32> {
    let n = WAVES as i32;
    (-n..=n).filter(|&w| w != 0)
}

/// What was sent, over time, and its usual level.
struct Wave {
    x: Vec<Complex32>,
    rms: f32,
    /// What a clock that is off puts there.
    late: Vec<Complex32>,
}

/// The level of a sample as (lower one of `LEVELS`, part of the next one, slope).
fn between(u: f32) -> (usize, f32, f32) {
    let j = LEVELS.iter().rposition(|&l| u >= l).unwrap_or(0);
    if j + 1 == LEVELS.len() {
        return (j - 1, 1.0, 0.0);
    }
    let step = LEVELS[j + 1] - LEVELS[j];
    (j, (u - LEVELS[j]) / step, 1.0 / step)
}

impl Bend {
    pub fn new(carriers: impl Iterator<Item = i32>) -> Self {
        let mut p = FftPlanner::new();
        Bend {
            fft: p.plan_fft_forward(SAMPLES),
            back: p.plan_fft_inverse(SAMPLES),
            at: carriers.map(|k| k.rem_euclid(SAMPLES as i32) as usize).collect(),
        }
    }

    /// Time to all carriers.
    fn carriers(&self, mut z: Vec<Complex32>) -> Vec<Complex32> {
        self.fft.process(&mut z);
        self.at.iter().map(|&k| z[k] / SAMPLES as f32).collect()
    }

    /// Some carriers to time.
    fn wave(&self, on: impl Iterator<Item = (usize, Complex32)>) -> Vec<Complex32> {
        let mut z = vec![ZERO; SAMPLES];
        on.for_each(|(i, v)| z[self.at[i]] = v);
        self.back.process(&mut z);
        z
    }

    fn sent(&self, lit: &[usize], sent: &[Complex32]) -> Wave {
        let power: f32 = sent.iter().map(|s| s.norm_sqr()).sum();
        let mut late = self.wave(lit.iter().zip(sent).map(|(&i, s)| (i, s * (self.carrier(i) as f32 / SIDE as f32))));
        late.iter_mut().enumerate().for_each(|(t, x)| *x *= time(t));
        Wave { x: self.wave(lit.iter().copied().zip(sent.iter().copied())), rms: power.sqrt().max(1e-20), late }
    }

    /// What the gain makes of a wave, on all carriers.
    fn bent(&self, w: &Wave, gain: &[Complex32; GAINS]) -> Vec<Complex32> {
        let over = self.over(gain);
        let z = w.x.iter().zip(&over).zip(&w.late).enumerate();
        let z = z.map(|(t, ((&x, o), late))| x * (by_level(gain, x.norm() / w.rms).0 + o + gain[TURN] * time(t)) + gain[CLOCK] * late);
        self.carriers(z.collect())
    }

    /// The gain's waves over the time.
    fn over(&self, gain: &[Complex32; GAINS]) -> Vec<Complex32> {
        let mut z = vec![ZERO; SAMPLES];
        waves().zip(&gain[LEVELS.len()..TURN]).for_each(|(w, g)| z[w.rem_euclid(SAMPLES as i32) as usize] = *g);
        self.back.process(&mut z);
        z
    }

    /// The codes' carriers `lit` and the gain that make `y` (all carriers; the others
    /// of the half `out` do not count, see `left_out`), from where an earlier fit
    /// left the gain.
    pub fn fit(&self, y: &[Complex32], lit: &[usize], from: Option<&Bent>, out: usize) -> Bent {
        let counts: Vec<bool> = (0..y.len()).map(|i| !left_out(i, out) || lit.binary_search(&i).is_ok()).collect();
        let flat = || std::array::from_fn(|j| Complex32::new(if j < LEVELS.len() { 1.0 } else { 0.0 }, 0.0));
        let mut b = Bent { lit: lit.to_vec(), sent: lit.iter().map(|&i| y[i]).collect(), gain: flat() };
        if let Some(f) = from {
            b.gain = f.gain;
            for (l, s) in f.lit.iter().zip(&f.sent) {
                if let Some(n) = lit.iter().position(|i| i == l) {
                    b.sent[n] = *s;
                }
            }
        }
        let left = |b: &Bent| -> (Wave, Vec<Complex32>, f32) {
            let w = self.sent(&b.lit, &b.sent);
            let r: Vec<Complex32> =
                y.iter().zip(self.bent(&w, &b.gain)).zip(&counts).map(|((y, m), &c)| if c { y - m } else { ZERO }).collect();
            let e = r.iter().map(|r| r.norm_sqr()).sum();
            (w, r, e)
        };
        let (mut w, mut r, mut e) = left(&b);
        // (the gain alone first: far from flat, both at once go astray)
        for n in 0..=STEPS {
            let (dx, dg) = self.step(&w, &b.gain, if n == 0 { &[] } else { &b.lit }, &r, &counts);
            // (a step too long is shortened)
            let next = [1.0, 0.5, 0.25].iter().find_map(|&by| {
                let mut next = b.clone();
                next.sent.iter_mut().zip(&dx).for_each(|(s, d)| *s += d * by);
                next.gain.iter_mut().zip(&dg).for_each(|(g, d)| *g += d * by);
                let (w, r, left) = left(&next);
                (left < e).then_some((next, w, r, left))
            });
            let small = next.as_ref().is_none_or(|x| x.3 > 0.98 * e);
            if let Some(next) = next {
                (b, w, r, e) = next;
            }
            if small && n > 0 {
                break;
            }
        }
        b
    }

    /// The change of the carriers and of the gain that takes the most of `r` away
    /// (conjugate gradients on the equations made linear).
    fn step(
        &self,
        w: &Wave,
        gain: &[Complex32; GAINS],
        lit: &[usize],
        r: &[Complex32],
        counts: &[bool],
    ) -> (Vec<Complex32>, [Complex32; GAINS]) {
        // d(x g(|x|)) = p dx + q dx*
        let (mut p, mut q, mut place) = (Vec::with_capacity(SAMPLES), Vec::with_capacity(SAMPLES), Vec::with_capacity(SAMPLES));
        for (t, (&x, over)) in w.x.iter().zip(self.over(gain)).enumerate() {
            let a = x.norm().max(1e-20);
            let (g, slope) = by_level(gain, a / w.rms);
            p.push(g + over + gain[TURN] * time(t) + slope * (0.5 * a / w.rms));
            q.push(x * x * slope / (2.0 * a * w.rms));
            let (j, part, _) = between(a / w.rms);
            place.push((j, part));
        }
        // (each of the gain's changes scaled to do as much as one of a carrier: few
        // samples are at the low levels, and with next to no power)
        let mut share = [1e-6 * w.rms * w.rms; GAINS];
        for (x, &(j, part)) in w.x.iter().zip(&place) {
            let e = x.norm_sqr() / SAMPLES as f32;
            share[j] += e * (1.0 - part) * (1.0 - part);
            share[j + 1] += e * part * part;
        }
        share[LEVELS.len()..TURN].fill(w.rms * w.rms);
        share[TURN] += w.x.iter().enumerate().map(|(t, x)| (x * time(t)).norm_sqr()).sum::<f32>() / SAMPLES as f32;
        share[CLOCK] += w.late.iter().map(|x| x.norm_sqr()).sum::<f32>() / SAMPLES as f32;
        let s = share.map(|e| 1.0 / e.sqrt());
        // (the waves of both sides: of a real gain, with the phase it has)
        let way = usual(gain) / usual(gain).norm().max(1e-20);
        let real = |g: &mut [Complex32; GAINS]| {
            for w in 0..WAVES {
                let (a, b) = (LEVELS.len() + w, TURN - 1 - w);
                let half = 0.5 * (g[a] * way.conj() + (g[b] * way.conj()).conj());
                (g[a], g[b]) = (half * way, half.conj() * way);
            }
        };
        let ahead = |dx: &[Complex32], dg: &[Complex32; GAINS]| -> Vec<Complex32> {
            let mut dg: [Complex32; GAINS] = std::array::from_fn(|j| dg[j] * s[j]);
            real(&mut dg);
            let mut z = self.wave(lit.iter().copied().zip(dx.iter().copied()));
            let over = self.over(&dg);
            for (t, z) in z.iter_mut().enumerate() {
                let (j, part) = place[t];
                let d = dg[j] * (1.0 - part) + dg[j + 1] * part + over[t] + dg[TURN] * time(t);
                *z = p[t] * *z + q[t] * z.conj() + w.x[t] * d + w.late[t] * dg[CLOCK];
            }
            let mut y = self.carriers(z);
            y.iter_mut().zip(counts).filter(|c| !c.1).for_each(|(y, _)| *y = ZERO);
            y
        };
        let aback = |r: &[Complex32]| -> (Vec<Complex32>, [Complex32; GAINS]) {
            let v = self.wave(r.iter().copied().enumerate());
            let mut g = [ZERO; GAINS];
            let mut y: Vec<Complex32> = w.x.iter().zip(&v).map(|(x, v)| x.conj() * v / SAMPLES as f32).collect();
            g[TURN] = y.iter().enumerate().map(|(t, y)| y * time(t)).sum();
            for (y, &(j, part)) in y.iter().zip(&place) {
                g[j] += y * (1.0 - part);
                g[j + 1] += y * part;
            }
            self.fft.process(&mut y);
            g[CLOCK] = w.late.iter().zip(&v).map(|(x, v)| x.conj() * v).sum::<Complex32>() / SAMPLES as f32;
            waves().zip(&mut g[LEVELS.len()..TURN]).for_each(|(w, g)| *g = y[w.rem_euclid(SAMPLES as i32) as usize]);
            real(&mut g);
            let mut z: Vec<Complex32> = v.iter().enumerate().map(|(t, v)| p[t].conj() * v + q[t] * v.conj()).collect();
            self.fft.process(&mut z);
            let g = std::array::from_fn(|j| g[j] * s[j]);
            (lit.iter().map(|&i| z[self.at[i]] / SAMPLES as f32).collect(), g)
        };
        let dot = |a: &(Vec<Complex32>, [Complex32; GAINS]), b: &(Vec<Complex32>, [Complex32; GAINS])| -> f32 {
            a.0.iter().zip(&b.0).chain(a.1.iter().zip(&b.1)).map(|(a, b)| a.re * b.re + a.im * b.im).sum()
        };
        let mut x = (vec![ZERO; lit.len()], [ZERO; GAINS]);
        let mut g = aback(r);
        let mut d = g.clone();
        let mut gg = dot(&g, &g);
        let end = 1e-6 * gg;
        for _ in 0..TURNS {
            let ad = ahead(&d.0, &d.1);
            let along = ad.iter().map(|a| a.norm_sqr()).sum::<f32>() + DAMP * dot(&d, &d);
            if along <= 0.0 || gg <= end {
                break;
            }
            let by = gg / along;
            let back = aback(&ad);
            let each = |x: &mut Complex32, g: &mut Complex32, d: &Complex32, b: &Complex32| {
                *x += d * by;
                *g -= (b + d * DAMP) * by;
            };
            for n in 0..lit.len() {
                each(&mut x.0[n], &mut g.0[n], &d.0[n], &back.0[n]);
            }
            for n in 0..GAINS {
                each(&mut x.1[n], &mut g.1[n], &d.1[n], &back.1[n]);
            }
            let next = dot(&g, &g);
            let keep = next / gg;
            gg = next;
            d.0.iter_mut().zip(&g.0).for_each(|(d, g)| *d = g + *d * keep);
            d.1.iter_mut().zip(&g.1).for_each(|(d, g)| *d = g + *d * keep);
        }
        real(&mut x.1);
        (x.0, std::array::from_fn(|j| x.1[j] * s[j]))
    }

    /// What a fit puts on all carriers.
    pub fn made(&self, b: &Bent) -> Vec<Complex32> {
        self.bent(&self.sent(&b.lit, &b.sent), &b.gain)
    }

    /// The power on each carrier left out that a fit explains (at the mean) in the null
    /// symbols it was made of, and what its codes explain besides, otherwise in every
    /// one of them: by a gain that moves (a gain step), by a phase that does (phase
    /// noise), each with their image (I/Q out of balance). By carrier, each left out of
    /// every other symbol.
    pub fn explains_each(&self, b: &Bent, symbols: &[Vec<Complex32>]) -> (Vec<f32>, [Vec<f32>; 2]) {
        let made = self.made(b);
        let usual = usual(&b.gain);
        let n = self.at.len();
        let mut each = vec![0.0; n];
        let mut out = [vec![0.0; n], vec![0.0; n]];
        for (s, y) in symbols.iter().enumerate() {
            // (as sent in this one: two transmitters turn against each other)
            let sent: Vec<Complex32> =
                b.lit.iter().zip(&b.sent).map(|(&i, s)| y[i] * s * made[i].conj() / made[i].norm_sqr().max(1e-30)).collect();
            let bent = self.bent(&self.sent(&b.lit, &sent), &b.gain);
            each.iter_mut().zip(y.iter().zip(&bent)).for_each(|(e, (y, m))| *e += (m.conj() * y).re / symbols.len() as f32);
            let left: Vec<Complex32> = y.iter().zip(&bent).map(|(y, m)| y - m).collect();
            // each kind of it (a real number of each) by the carriers it is on
            let moved = |w: i32| b.lit.iter().zip(&sent).filter_map(move |(&i, &s)| Some((self.index(self.carrier(i) + w)?, s * usual)));
            let lit = |i: usize| b.lit.binary_search(&i).is_ok();
            const J: Complex32 = Complex32::new(0.0, 1.0);
            let mut kinds: Vec<Vec<(usize, Complex32)>> = Vec::with_capacity(2 * WAVES + 2);
            for w in 1..=WAVES as i32 {
                kinds.push(moved(w).chain(moved(-w)).collect());
                kinds.push(moved(w).map(|(i, s)| (i, J * s)).chain(moved(-w).map(|(i, s)| (i, -J * s))).collect());
            }
            let image = || b.lit.iter().zip(&sent).filter_map(|(&i, s)| Some((self.index(-self.carrier(i))?, s.conj())));
            kinds.push(image().collect());
            kinds.push(image().map(|(i, s)| (i, J * s)).collect());
            for kind in &mut kinds {
                kind.retain(|k| !lit(k.0));
                let by = 1.0 / kind.iter().map(|k| k.1.norm_sqr()).sum::<f32>().max(1e-30).sqrt();
                kind.iter_mut().for_each(|k| k.1 *= by);
            }
            let times = (0..symbols.len()).filter(|t| t % 2 == s % 2).count() as f32;
            for (phase, out) in out.iter_mut().enumerate() {
                // (which of them a carrier has: few)
                let mut on: Vec<Vec<(usize, Complex32)>> = vec![Vec::new(); n];
                for (j, kind) in kinds.iter().enumerate() {
                    let by = if phase == 1 && j < 2 * WAVES { J } else { Complex32::new(1.0, 0.0) };
                    // (moved to both sides, two of them may meet on one)
                    kind.iter().for_each(|&(i, v)| match on[i].last_mut() {
                        Some(x) if x.0 == j => x.1 += v * by,
                        _ => on[i].push((j, v * by)),
                    });
                }
                let mut m = vec![vec![0.0f32; kinds.len()]; kinds.len()];
                let mut v = vec![0.0f32; kinds.len()];
                for (_, (on, y)) in on.iter().zip(&left).enumerate().filter(|(i, _)| !left_out(*i, s % 2)) {
                    for (a, &(j, x)) in on.iter().enumerate() {
                        v[j] += (x.conj() * y).re;
                        on[..=a].iter().for_each(|&(k, z)| m[j][k] += (x.conj() * z).re);
                    }
                }
                let part = solve(&root(m), v);
                for (i, out) in out.iter_mut().enumerate().filter(|(i, _)| left_out(*i, s % 2)) {
                    let besides: Complex32 = on[i].iter().map(|&(j, x)| x * part[j]).sum();
                    *out += (besides.conj() * left[i]).re / times;
                }
            }
        }
        (each, out)
    }

    /// The carrier (from the centre) at a place in the multiplex, and back.
    fn carrier(&self, i: usize) -> i32 {
        let k = self.at[i] as i32;
        if k > SAMPLES as i32 / 2 {
            k - SAMPLES as i32
        } else {
            k
        }
    }

    fn index(&self, k: i32) -> Option<usize> {
        (k != 0 && k.abs() <= SIDE).then(|| (k + SIDE - (k > 0) as i32) as usize)
    }

    /// How far the carriers lie off their bins (parts of the spacing), by the fit to
    /// `y`: the phase turns evenly over the symbol. And the variance of that. None when
    /// more is left beside the carriers than the turn puts there: another
    /// transmitter's, which would pass for it.
    pub fn offset(&self, y: &[Complex32], b: &Bent, out: usize) -> Option<(f32, f32)> {
        let usual = usual(&b.gain);
        // (on one half a clock that is off looks much the same: with what that does
        // to the middle of the half)
        let clock = b.gain[CLOCK] * if out == 0 { 0.5 } else { -0.5 };
        let o = ((b.gain[TURN] + clock) / usual).im / std::f32::consts::TAU;
        let all = self.made(b);
        let mut still = b.clone();
        still.gain[TURN] -= usual * Complex32::new(0.0, std::f32::consts::TAU * o);
        let still = self.made(&still);
        let left: Vec<Complex32> = y.iter().zip(&all).map(|(y, a)| y - a).collect();
        let noise = median(&left) / std::f32::consts::LN_2;
        let power = b.sent.iter().map(|s| (s * usual).norm_sqr()).sum::<f32>().max(1e-30);
        let (mut by_turn, mut others) = (0.0, 0.0);
        for i in (0..y.len()).filter(|&i| !left_out(i, out) && b.lit.binary_search(&i).is_err()) {
            if i.checked_sub(1).is_some_and(|i| b.lit.binary_search(&i).is_ok()) || b.lit.binary_search(&(i + 1)).is_ok() {
                by_turn += (all[i] - still[i]).norm_sqr();
                others += left[i].norm_sqr() - 1.05 * noise;
            }
        }
        // (a turn of one spreads over the waves by 1 / w to both sides)
        let shape: f32 = waves().map(|w| 1.0 / (w * w) as f32).sum();
        (others < by_turn).then_some((o, noise / (2.0 * power * shape)))
    }
}

/// The time over the symbol, -0.5 to 0.5.
fn time(t: usize) -> f32 {
    t as f32 / SAMPLES as f32 - 0.5
}

/// The gain at the usual level.
fn usual(gain: &[Complex32; GAINS]) -> Complex32 {
    gain[LEVELS.iter().position(|&l| l == 1.0).unwrap_or(0)]
}

/// The median power of some carriers.
pub fn median(v: &[Complex32]) -> f32 {
    let mut p: Vec<f32> = v.iter().map(|v| v.norm_sqr()).collect();
    let middle = p.len() / 2;
    *p.select_nth_unstable_by(middle, |a, b| a.total_cmp(b)).1
}

/// The Cholesky root of a matrix (symmetric, one on its diagonal), and the solution
/// of equations with it.
fn root(mut m: Vec<Vec<f32>>) -> Vec<Vec<f32>> {
    for i in 0..m.len() {
        m[i][i] += 1e-3;
        for j in 0..=i {
            let s: f32 = (0..j).map(|k| m[i][k] * m[j][k]).sum();
            m[i][j] = if i == j { (m[i][i] - s).max(1e-6).sqrt() } else { (m[i][j] - s) / m[j][j] };
        }
    }
    m
}

fn solve(root: &[Vec<f32>], mut v: Vec<f32>) -> Vec<f32> {
    for i in 0..v.len() {
        let s: f32 = (0..i).map(|k| root[i][k] * v[k]).sum();
        v[i] = (v[i] - s) / root[i][i];
    }
    for i in (0..v.len()).rev() {
        let s: f32 = (i + 1..v.len()).map(|k| root[k][i] * v[k]).sum();
        v[i] = (v[i] - s) / root[i][i];
    }
    v
}

/// The gain at a level (without its waves), and its slope by the level.
fn by_level(gain: &[Complex32; GAINS], u: f32) -> (Complex32, Complex32) {
    let (j, part, slope) = between(u);
    (gain[j] * (1.0 - part) + gain[j + 1] * part, (gain[j + 1] - gain[j]) * slope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::prs_phase_quadrant;
    use crate::tii::{tii_pattern, TiiDecoder};

    fn uniform(seed: &mut u64) -> f32 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (((*seed >> 11) as f64 / (1u64 << 53) as f64) as f32).max(1e-7)
    }

    fn all() -> impl Iterator<Item = i32> {
        [-768i32, -384, 1, 385].into_iter().flat_map(|s| s..s + 384)
    }

    /// The codes told at the last of some null symbols, all bent together by a
    /// gain, their carriers `off` the bins. A code: main ID, comb, amplitude, delay
    /// (samples). And the offset found.
    fn told(tx: &[(u8, u8, f32, f32)], off: f32, gain: impl Fn(f32) -> Complex32) -> (Vec<(u8, u8)>, f32) {
        let b = Bend::new(all());
        let carrier: Vec<i32> = all().collect();
        let mut seed = 3;
        let mut dec = TiiDecoder::new();
        let mut told = Vec::new();
        for n in 0..200 {
            let mut sent = vec![ZERO; b.at.len()];
            for &(main, sub, level, delay) in tx.iter().filter(|_| n % 2 == 0) {
                for i in code(main, sub as usize) {
                    let turns = prs_phase_quadrant(carrier[i & !1]) as f32 / 4.0 - carrier[i] as f32 * delay / crate::consts::T_U as f32;
                    sent[i] += Complex32::from_polar(level, std::f32::consts::TAU * turns);
                }
            }
            let x = b.wave(sent.into_iter().enumerate());
            let rms = (x.iter().map(|x| x.norm_sqr()).sum::<f32>() / x.len() as f32).sqrt().max(1e-9);
            let y = b.carriers(
                x.into_iter()
                    .enumerate()
                    .map(|(t, x)| x * gain(x.norm() / rms) * Complex32::from_polar(1.0, std::f32::consts::TAU * off * time(t)))
                    .collect(),
            );
            let mut fft = vec![ZERO; crate::consts::T_U];
            for (y, &k) in y.into_iter().zip(&carrier) {
                let noise = Complex32::from_polar((-uniform(&mut seed).ln()).sqrt(), std::f32::consts::TAU * uniform(&mut seed));
                fft[k.rem_euclid(crate::consts::T_U as i32) as usize] = y + noise;
            }
            if let Some(codes) = dec.push(&fft) {
                told = codes.iter().map(|c| (c.main, c.sub)).collect();
            }
        }
        told.sort_unstable();
        (told, dec.off)
    }

    /// Transmitters are told, also beside the strong one, and none that nobody sends.
    #[test]
    fn only_transmitters_are_told_when_bent() {
        let cut = |u: f32| Complex32::from_polar(1.0 / (u * u + 0.3).sqrt(), 0.2 * u);
        assert_eq!(told(&[(1, 1, 60.0, 0.0)], 0.0, cut).0, vec![(1, 1)]);
        let two = [(1, 1, 60.0, 0.0), (1, 2, 24.0, 90.0), (30, 10, 3.0, -40.0)];
        assert_eq!(told(&two, 0.0, |u| Complex32::new(1.0 - 0.04 * u * u, 0.0)).0, vec![(1, 1), (1, 2), (30, 10)]);
    }

    /// A transmitter beside, not among the codes, is not taken for an offset.
    #[test]
    fn a_transmitter_left_out_is_no_offset() {
        let b = Bend::new(all());
        let mut seed = 11;
        let (strong, beside) = (code(4, 4), code(4, 5));
        for off in [0.0, 0.01] {
            let y = symbol(&b, &[(strong.clone(), 100.0), (beside.clone(), 60.0)], off, |_| Complex32::new(1.0, 0.0), &mut seed);
            let fit = b.fit(&y, &strong, None, 0);
            assert_eq!(b.offset(&y, &fit, 0), None, "off by {off}");
        }
    }

    /// The carriers' offset is found wherever the window lies in the null symbol, and
    /// with a transmitter on the comb beside (most of it: what is left the fit knows).
    #[test]
    fn the_offset_is_found() {
        let codes = |delay: f32| [(1, 1, 60.0, delay), (1, 2, 40.0, delay + 120.0)];
        for (delay, off) in [(0.0, 0.02), (430.0, 0.02), (-430.0, -0.02), (300.0, 0.0)] {
            let (told, found) = told(&codes(delay), off, |_| Complex32::new(1.0, 0.0));
            assert_eq!(told, vec![(1, 1), (1, 2)], "delay {delay}, off {off}");
            assert!((found - off).abs() < 0.002 + 0.25 * off.abs(), "off by {found}, not {off}, delay {delay}");
        }
    }

    fn code(main: u8, sub: usize) -> Vec<usize> {
        let groups = (0..8).filter(move |g| tii_pattern(main) & (0x80 >> g) != 0);
        let mut v: Vec<usize> =
            groups.flat_map(|g| (0..4).flat_map(move |b| (0..2).map(move |i| 384 * b + 48 * g + 2 * sub + i))).collect();
        v.sort_unstable();
        v
    }

    /// Codes (carriers, amplitude) `off` their bins, all through a gain by the
    /// level, in noise of power one.
    fn symbol(b: &Bend, codes: &[(Vec<usize>, f32)], off: f32, gain: impl Fn(f32) -> Complex32, seed: &mut u64) -> Vec<Complex32> {
        let mut sent = vec![ZERO; b.at.len()];
        for (code, level) in codes {
            for c in code.chunks(2) {
                let phase = std::f32::consts::TAU * uniform(seed);
                c.iter().for_each(|&i| sent[i] = Complex32::from_polar(*level, phase));
            }
        }
        let x = b.wave(sent.into_iter().enumerate());
        let rms = (x.iter().map(|x| x.norm_sqr()).sum::<f32>() / x.len() as f32).sqrt();
        let turn = |t: usize| Complex32::from_polar(1.0, std::f32::consts::TAU * off * time(t));
        let y = b.carriers(x.iter().enumerate().map(|(t, &x)| x * gain(x.norm() / rms) * turn(t)).collect());
        y.into_iter().map(|y| y + Complex32::from_polar((-uniform(seed).ln()).sqrt(), std::f32::consts::TAU * uniform(seed))).collect()
    }

    /// The power on some carriers by the fits that leave them out.
    fn by_fit(b: &Bend, fits: &[Bent; 2], y: &[Complex32], on: &[usize]) -> f32 {
        let of = [0, 1].map(|out| b.explains_each(&fits[out], &[y.to_vec()]).0);
        on.iter().map(|&i| of[i / 768][i]).sum::<f32>() / on.len() as f32
    }

    fn power(y: &[Complex32], on: &[usize]) -> f32 {
        on.iter().map(|&i| y[i].norm_sqr()).sum::<f32>() / on.len() as f32
    }

    /// A tuner that cuts the peaks off: what comes out on the combs beside is all
    /// from the strong code.
    #[test]
    fn a_bent_code_makes_the_ones_beside_it() {
        let b = Bend::new(all());
        let mut seed = 5;
        let strong = code(1, 1);
        for off in [0.0, 0.02] {
            let y = symbol(&b, &[(strong.clone(), 100.0)], off, |u| Complex32::from_polar(1.0 / (u * u + 0.3).sqrt(), 0.2 * u), &mut seed);
            let fits = [0, 1].map(|out| b.fit(&y, &strong, None, out));
            for sub in [0, 2, 3] {
                let (is, by) = (power(&y, &code(1, sub)) - 1.0, by_fit(&b, &fits, &y, &code(1, sub)));
                assert!(is > 4.0, "nothing on comb {sub}: {is}");
                assert!((is / by).log10().abs() < 0.15, "comb {sub}: {is} is there, {by} by the fit");
            }
            let (o, variance) = b.offset(&y, &fits[0], 0).unwrap_or_default();
            // (one look gives most of a large one, the next the rest)
            assert!((o - off).abs() < 0.001 + 0.4 * off, "off by {o}, not {off} (variance {variance})");
        }
    }

    /// Without a bend, and with one, a transmitter of its own is not explained.
    #[test]
    fn a_transmitter_beside_a_bent_code_stays() {
        let b = Bend::new(all());
        let mut seed = 9;
        let (strong, weak) = (code(1, 1), code(1, 2));
        for bend in [0.0, 0.05] {
            let y =
                symbol(&b, &[(strong.clone(), 100.0), (weak.clone(), 25.0)], 0.0, |u| Complex32::new(1.0 - bend * u * u, 0.0), &mut seed);
            let fits = [0, 1].map(|out| b.fit(&y, &strong, None, out));
            let (is, by) = (power(&y, &weak), by_fit(&b, &fits, &y, &weak));
            assert!(is > 6.0 * by, "{is} is there, {by} by the fit (bend {bend})");
        }
    }
}
