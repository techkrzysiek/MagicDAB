//! Soft decision Viterbi decoder for the DAB mother code
//! (K = 7, rate 1/4, polynomials 133, 171, 145, 133 octal).
//!
//! Soft inputs are `i8`, positive values mean bit 0, negative bit 1 and zero
//! is an erasure (punctured position).

const POLYS: [u8; 4] = [0o133, 0o171, 0o145, 0o133];
const STATES: usize = 64;

pub struct Viterbi {
    /// Expected output bits (4 bit pattern) of each butterfly with input 0
    /// from its even predecessor (register value 2i): the other three
    /// branches of the butterfly are its complement or itself, as every
    /// polynomial of the code has its first and last tap (see decode).
    outputs: [u8; 32],
    decisions: Vec<u64>,
    /// Per step and state: how far the two paths into the state were apart
    /// (decode_reliable only), and along the decoded path its state and that
    /// margin per step (for `alternatives`).
    margins: Vec<[i16; STATES]>,
    path_states: Vec<u8>,
    path_margins: Vec<u16>,
}

/// A competing path where the decoder made a close call (list Viterbi): the
/// output bits in which it differs from the decoded one, and how far its
/// metric was behind (the margin where the two met again). The second best
/// path through the whole trellis is the alternative with the least margin.
#[derive(Clone, Debug)]
pub struct Alternative {
    pub margin: u16,
    pub flips: Vec<u32>,
}

/// Steps back an alternative may run before it has to meet the decoded path
/// again (error events of this code are mostly much shorter).
const MAX_EVENT: usize = 64;

/// Steps after a bit within which the paths that differ in it meet again:
/// error events of this code mostly end within this, so the closest call in
/// the window is how sure the decoder was of the bit.
const RELIABILITY_WINDOW: usize = 24;

impl Default for Viterbi {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn parity(x: u8) -> u8 {
    (x.count_ones() & 1) as u8
}

/// Expected output bits for a 7 bit register value (bit 6 the newest input
/// bit a_i, bit 0 a_{i-6}).
fn output_bits(w: u8) -> u8 {
    let mut o = 0u8;
    for (j, &p) in POLYS.iter().enumerate() {
        o |= parity(w & p) << (3 - j);
    }
    o
}

impl Viterbi {
    pub fn new() -> Self {
        let mut outputs = [0u8; 32];
        for (i, out) in outputs.iter_mut().enumerate() {
            *out = output_bits(2 * i as u8);
        }
        Viterbi { outputs, decisions: Vec::new(), margins: Vec::new(), path_states: Vec::new(), path_margins: Vec::new() }
    }

    /// Decode `soft` (length 4 * (n + 6)) into `n` bits. The encoder is
    /// assumed to start and end in state zero (6 tail bits).
    ///
    /// Every polynomial has its first and last tap, so the four branches of
    /// the butterfly of predecessors 2i, 2i+1 and successors i, i+32 expect
    /// the bits b, !b, !b, b: one branch metric per butterfly (the metric of
    /// the complement is its negative). The add-compare-select is then the
    /// same for all 32 butterflies, which the compiler turns into vector
    /// instructions (NEON, SSE).
    ///
    /// The path metrics are 16 bit, twice as many in a vector register (on
    /// a Raspberry Pi 3B+ a fifth faster than 32 bit, the same on x86). They
    /// wrap around and are compared by their difference, which stays far
    /// below 2^15 (the 64 states lie a few branch metrics of at most 508
    /// apart), so they need no normalisation; the states not reachable yet
    /// start 8192 below state 0 instead of minus infinity.
    pub fn decode(&mut self, soft: &[i8], out: &mut Vec<u8>) {
        self.run::<false>(soft, &[], out, &mut Vec::new());
    }

    /// Decode like `decode`, and how sure of each byte of the output (8 bits
    /// each) the decoder was: the smallest margin between the surviving path
    /// and its rival over the steps where a wrong bit would be decided
    /// (0: a toss-up). Bytes to erase for Reed-Solomon decoding.
    pub fn decode_reliable(&mut self, soft: &[i8], out: &mut Vec<u8>, byte_margins: &mut Vec<u16>) {
        self.run::<true>(soft, &[], out, byte_margins);
    }

    /// Decode like `decode_reliable` with some of the bits known (`known[t]`
    /// 0 or 1 for output bit `t`, anything else: not known): no path with
    /// another value of such a bit survives. For a second decoding once an
    /// outer code has made bits sure (DAB+: the bytes of the codewords
    /// Reed-Solomon corrected, dabplus.rs).
    pub fn decode_known(&mut self, soft: &[i8], known: &[u8], out: &mut Vec<u8>, byte_margins: &mut Vec<u16>) {
        self.run::<true>(soft, known, out, byte_margins);
    }

    fn run<const MARGINS: bool>(&mut self, soft: &[i8], known: &[u8], out: &mut Vec<u8>, byte_margins: &mut Vec<u16>) {
        let steps = soft.len() / 4;
        out.clear();
        byte_margins.clear();
        if steps < 6 {
            return;
        }
        if MARGINS {
            self.margins.clear();
            self.margins.reserve(steps);
        }
        let mut m = [-8192i16; STATES];
        m[0] = 0;
        self.decisions.clear();
        self.decisions.reserve(steps);
        let mut bm = [0i16; 16];
        let mut even = [0i16; 32];
        let mut odd = [0i16; 32];
        let mut b = [0i16; 32];
        let mut take = [0u8; STATES];
        for step in 0..steps {
            let s = &soft[step * 4..step * 4 + 4];
            let r = [s[0] as i16, s[1] as i16, s[2] as i16, s[3] as i16];
            for (pattern, x) in bm.iter_mut().enumerate() {
                // expected bit 0 -> +r, expected bit 1 -> -r
                let mut acc = 0i16;
                for (j, &rj) in r.iter().enumerate() {
                    acc += if (pattern >> (3 - j)) & 1 == 0 { rj } else { -rj };
                }
                *x = acc;
            }
            for i in 0..32 {
                even[i] = m[2 * i];
                odd[i] = m[2 * i + 1];
                b[i] = bm[self.outputs[i] as usize];
            }
            // successor i: input 0 (from 2i: +b, from 2i+1: -b);
            // successor i + 32: input 1 (from 2i: -b, from 2i+1: +b)
            for i in 0..32 {
                let (m00, m01) = (even[i].wrapping_add(b[i]), odd[i].wrapping_sub(b[i]));
                let (m10, m11) = (even[i].wrapping_sub(b[i]), odd[i].wrapping_add(b[i]));
                let (t0, t1) = (m01.wrapping_sub(m00) > 0, m11.wrapping_sub(m10) > 0);
                m[i] = if t0 { m01 } else { m00 };
                m[i + 32] = if t1 { m11 } else { m10 };
                take[i] = t0 as u8;
                take[i + 32] = t1 as u8;
            }
            // A known bit is, six steps on, the oldest bit of the two states a
            // butterfly comes from: only the one with its value goes on.
            let forced = if step >= 6 { known.get(step - 6).copied().filter(|&k| k < 2) } else { None };
            if let Some(k) = forced {
                for i in 0..32 {
                    if k == 1 {
                        m[i] = odd[i].wrapping_sub(b[i]);
                        m[i + 32] = odd[i].wrapping_add(b[i]);
                    } else {
                        m[i] = even[i].wrapping_add(b[i]);
                        m[i + 32] = even[i].wrapping_sub(b[i]);
                    }
                }
                take = [k; STATES];
            }
            let mut dec = 0u64;
            for (i, &t) in take.iter().enumerate() {
                dec |= (t as u64) << i;
            }
            self.decisions.push(dec);
            if MARGINS {
                let mut g = [0i16; STATES];
                for i in 0..32 {
                    g[i] = odd[i].wrapping_sub(b[i]).wrapping_sub(even[i].wrapping_add(b[i])).wrapping_abs();
                    g[i + 32] = odd[i].wrapping_add(b[i]).wrapping_sub(even[i].wrapping_sub(b[i])).wrapping_abs();
                }
                // (no call at all where the bit was known)
                if forced.is_some() {
                    g = [i16::MAX; STATES];
                }
                self.margins.push(g);
            }
        }

        // trace back from state 0 (terminated trellis)
        let mut bits = vec![0u8; steps];
        let mut path = if MARGINS { vec![0u16; steps] } else { Vec::new() };
        if MARGINS {
            self.path_states.clear();
            self.path_states.resize(steps, 0);
        }
        let mut state = 0usize;
        for step in (0..steps).rev() {
            bits[step] = (state >> 5) as u8;
            if MARGINS {
                path[step] = self.margins[step][state].max(0) as u16;
                self.path_states[step] = state as u8;
            }
            let b = ((self.decisions[step] >> state) & 1) as usize;
            state = ((state << 1) & 0x3f) | b;
        }
        out.extend_from_slice(&bits[..steps - 6]);
        if MARGINS {
            self.path_margins.clear();
            self.path_margins.extend_from_slice(&path);
            // a bit: the closest call from its step on through the window
            let n = steps - 6;
            let mut bit = vec![0u16; n];
            for (t, m) in bit.iter_mut().enumerate() {
                *m = path[t..(t + RELIABILITY_WINDOW).min(steps)].iter().copied().min().unwrap_or(0);
            }
            byte_margins.extend(bit.chunks(8).map(|c| c.iter().copied().min().unwrap_or(0)));
        }
    }
}

impl Viterbi {
    /// Up to `max` competing paths of the last `decode_reliable`, closest
    /// first: at each of the closest calls along the decoded path, the losing
    /// branch traced back until it meets the decoded path again.
    pub fn alternatives(&self, max: usize) -> Vec<Alternative> {
        let steps = self.path_states.len();
        if steps < 7 || self.path_margins.len() != steps || self.decisions.len() < steps {
            return Vec::new();
        }
        let n = steps - 6;
        let mut order: Vec<usize> = (1..steps).collect();
        order.sort_by_key(|&t| self.path_margins[t]);
        let mut found: Vec<Alternative> = Vec::new();
        for t in order {
            if found.len() >= max {
                break;
            }
            let s = self.path_states[t] as usize;
            let b = ((self.decisions[t] >> s) & 1) as usize;
            // the losing branch into state s at step t: its state at step t - 1
            let mut c = ((s << 1) & 0x3f) | (b ^ 1);
            let mut flips = Vec::new();
            let mut merged = false;
            for u in (0..t).rev() {
                if t - u > MAX_EVENT {
                    break;
                }
                let own = self.path_states[u] as usize;
                if c == own {
                    merged = true;
                    break;
                }
                if (c >> 5) != (own >> 5) && u < n {
                    flips.push(u as u32);
                }
                c = ((c << 1) & 0x3f) | ((self.decisions[u] >> c) & 1) as usize;
                // (before the first step both paths start in state 0)
                if u == 0 {
                    merged = c == 0;
                }
            }
            if !merged || flips.is_empty() {
                continue;
            }
            flips.reverse();
            if found.iter().any(|a| a.flips == flips) {
                continue;
            }
            found.push(Alternative { margin: self.path_margins[t], flips });
        }
        found
    }
}

/// The encoder of the mother code: `bits` and the 6 tail bits, 4 bits for each.
pub fn encode(bits: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity((bits.len() + 6) * 4);
    let mut reg: u8 = 0;
    for &b in bits.iter().chain([0u8; 6].iter()) {
        reg = ((b & 1) << 6) | (reg >> 1);
        for &p in POLYS.iter() {
            out.push(parity(reg & p));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // the decoder of before (four branch metrics per butterfly), as it was
    struct OldViterbi {
        /// Expected output bits (4 bit pattern) for every 7 bit register value.
        outputs: [u8; 128],
        metrics: [i32; STATES],
        next: [i32; STATES],
        decisions: Vec<u64>,
    }

    impl OldViterbi {
        pub fn new() -> Self {
            let mut outputs = [0u8; 128];
            for (w, out) in outputs.iter_mut().enumerate() {
                // bit 6 = newest input bit a_i, bit 0 = a_{i-6}
                let mut o = 0u8;
                for (j, &p) in POLYS.iter().enumerate() {
                    o |= parity(w as u8 & p) << (3 - j);
                }
                *out = o;
            }
            OldViterbi { outputs, metrics: [0; STATES], next: [0; STATES], decisions: Vec::new() }
        }

        /// Decode `soft` (length 4 * (n + 6)) into `n` bits. The encoder is
        /// assumed to start and end in state zero (6 tail bits).
        pub fn decode(&mut self, soft: &[i8], out: &mut Vec<u8>) {
            let steps = soft.len() / 4;
            out.clear();
            if steps < 6 {
                return;
            }
            self.metrics = [i32::MIN / 2; STATES];
            self.metrics[0] = 0;
            self.decisions.clear();
            self.decisions.reserve(steps);

            let mut bm = [0i32; 16];
            for step in 0..steps {
                let s = &soft[step * 4..step * 4 + 4];
                let r = [s[0] as i32, s[1] as i32, s[2] as i32, s[3] as i32];
                for (pattern, m) in bm.iter_mut().enumerate() {
                    // expected bit 0 -> +r, expected bit 1 -> -r
                    let mut acc = 0;
                    for j in 0..4 {
                        let bit = (pattern >> (3 - j)) & 1;
                        acc += if bit == 0 { r[j] } else { -r[j] };
                    }
                    *m = acc;
                }
                let mut dec = 0u64;
                // butterflies: predecessors 2i, 2i+1 -> successors i (input 0), i+32 (input 1)
                for i in 0..32 {
                    let p0 = 2 * i;
                    let p1 = 2 * i + 1;
                    // successor i, input bit 0: w = (0 << 6) | p
                    let m00 = self.metrics[p0] + bm[self.outputs[p0] as usize];
                    let m01 = self.metrics[p1] + bm[self.outputs[p1] as usize];
                    // successor i + 32, input bit 1: w = (1 << 6) | p
                    let m10 = self.metrics[p0] + bm[self.outputs[64 | p0] as usize];
                    let m11 = self.metrics[p1] + bm[self.outputs[64 | p1] as usize];
                    if m01 > m00 {
                        self.next[i] = m01;
                        dec |= 1 << i;
                    } else {
                        self.next[i] = m00;
                    }
                    if m11 > m10 {
                        self.next[i + 32] = m11;
                        dec |= 1 << (i + 32);
                    } else {
                        self.next[i + 32] = m10;
                    }
                }
                std::mem::swap(&mut self.metrics, &mut self.next);
                // keep metrics bounded
                if step & 63 == 63 {
                    let max = *self.metrics.iter().max().unwrap();
                    for m in self.metrics.iter_mut() {
                        *m -= max;
                    }
                }
                self.decisions.push(dec);
            }

            // trace back from state 0 (terminated trellis)
            let mut bits = vec![0u8; steps];
            let mut state = 0usize;
            for step in (0..steps).rev() {
                bits[step] = (state >> 5) as u8;
                let b = ((self.decisions[step] >> state) & 1) as usize;
                state = ((state << 1) & 0x3f) | b;
            }
            out.extend_from_slice(&bits[..steps - 6]);
        }
    }

    #[test]
    fn the_butterfly_has_one_branch_metric() {
        for i in 0..32u8 {
            let o = output_bits(2 * i);
            assert_eq!(output_bits(2 * i + 1), o ^ 0xF);
            assert_eq!(output_bits(64 | (2 * i)), o ^ 0xF);
            assert_eq!(output_bits(64 | (2 * i + 1)), o);
        }
    }

    #[test]
    fn the_same_bits_as_the_decoder_of_before() {
        let mut seed = 777u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            (seed >> 16) as u16
        };
        let (mut new, mut old) = (Viterbi::new(), OldViterbi::new());
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for case in 0..60 {
            let n = 100 + (rnd() as usize % 3000);
            let bits: Vec<u8> = (0..n).map(|_| (rnd() & 1) as u8).collect();
            // noisy soft bits, erasures, now and then pure noise
            let soft: Vec<i8> = encode(&bits)
                .iter()
                .map(|&x| {
                    let v = if x == 0 { 40 } else { -40 } + (rnd() % 161) as i32 - 80;
                    let v = if case % 10 == 9 { (rnd() % 255) as i32 - 127 } else { v };
                    if rnd() % 7 == 0 {
                        0
                    } else {
                        v.clamp(-127, 127) as i8
                    }
                })
                .collect();
            new.decode(&soft, &mut a);
            old.decode(&soft, &mut b);
            assert_eq!(a, b, "case {case}");
        }
    }

    #[test]
    fn the_same_bits_also_saturated_erased_and_noise() {
        let mut seed = 4242u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            (seed >> 16) as u16
        };
        let (mut v, mut old) = (Viterbi::new(), OldViterbi::new());
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for case in 0..200 {
            let n = 50 + (rnd() as usize % 4000);
            let bits: Vec<u8> = (0..n).map(|_| (rnd() & 1) as u8).collect();
            // clean, noisy, saturated, erased and pure noise
            let soft: Vec<i8> = encode(&bits)
                .iter()
                .map(|&x| {
                    let clean: i32 = if x == 0 { 127 } else { -127 };
                    let v = match case % 5 {
                        0 => clean,
                        1 => clean / 3 + (rnd() % 161) as i32 - 80,
                        2 => clean + (rnd() % 255) as i32 - 127,
                        3 if rnd() % 3 == 0 => 0,
                        3 => clean / 2,
                        _ => (rnd() % 255) as i32 - 127,
                    };
                    v.clamp(-127, 127) as i8
                })
                .collect();
            v.decode(&soft, &mut a);
            old.decode(&soft, &mut b);
            assert_eq!(a, b, "case {case}");
        }
    }

    /// Both decoders on this processor (`cargo test --release -- --ignored --nocapture timing`).
    #[test]
    #[ignore = "a measurement"]
    fn timing_of_both_decoders() {
        let bits: Vec<u8> = (0..3072).map(|i| ((i * 7 + i / 3) & 1) as u8).collect();
        let soft: Vec<i8> = encode(&bits).iter().map(|&x| if x == 0 { 50 } else { -50 }).collect();
        let (mut new, mut old) = (Viterbi::new(), OldViterbi::new());
        let mut out = Vec::new();
        for round in 0..2 {
            let t = std::time::Instant::now();
            for _ in 0..400 {
                new.decode(&soft, &mut out);
            }
            let tn = t.elapsed();
            let t = std::time::Instant::now();
            for _ in 0..400 {
                old.decode(&soft, &mut out);
            }
            let to = t.elapsed();
            println!("round {round}: new {:?}, old {:?} per 3072 bits", tn / 400, to / 400);
        }
    }

    #[test]
    fn roundtrip_with_errors() {
        let mut seed = 12345u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            (seed >> 16) as u8
        };
        let bits: Vec<u8> = (0..768).map(|_| rnd() & 1).collect();
        let coded = encode(&bits);
        let mut soft: Vec<i8> = coded.iter().map(|&b| if b == 0 { 60 } else { -60 }).collect();
        // flip a few symbols and erase others
        for i in (0..soft.len()).step_by(37) {
            soft[i] = -soft[i];
        }
        for i in (5..soft.len()).step_by(11) {
            soft[i] = 0;
        }
        let mut v = Viterbi::new();
        let mut out = Vec::new();
        v.decode(&soft, &mut out);
        assert_eq!(out, bits);
    }

    /// Bits known beforehand come out as given, whatever was received, and
    /// put the bits between them right where the decoder alone goes wrong.
    #[test]
    fn known_bits_come_out_as_given_and_help_their_neighbours() {
        let mut seed = 99u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            (seed >> 16) as u8
        };
        let bits: Vec<u8> = (0..768).map(|_| rnd() & 1).collect();
        let coded = encode(&bits);
        let mut v = Viterbi::new();
        let (mut out, mut margins) = (Vec::new(), Vec::new());
        // nothing received at all: every bit known gives every bit
        v.decode_known(&vec![0i8; coded.len()], &bits, &mut out, &mut margins);
        assert_eq!(out, bits);
        // received the other way round, strongly: the known bits still win
        let inverted: Vec<i8> = coded.iter().map(|&b| if b == 0 { -100 } else { 100 }).collect();
        v.decode_known(&inverted, &bits, &mut out, &mut margins);
        assert_eq!(out, bits);
        // noise that leaves the decoder errors; every third byte known
        let mut soft: Vec<i8> = coded
            .iter()
            .map(|&b| if b == 0 { 24i32 } else { -24 })
            .map(|a| (a + (rnd() as i32 % 96) - 48 + (rnd() as i32 % 96) - 48).clamp(-127, 127) as i8)
            .collect();
        for x in soft.iter_mut().skip(900).take(260) {
            *x = 0;
        }
        let mut plain = Vec::new();
        v.decode(&soft, &mut plain);
        let known: Vec<u8> = bits.iter().enumerate().map(|(t, &b)| if (t / 8) % 3 == 0 { b } else { 2 }).collect();
        v.decode_known(&soft, &known, &mut out, &mut margins);
        let errors = |o: &[u8]| o.iter().zip(&bits).filter(|(a, b)| a != b).count();
        assert!(errors(&plain) > 0, "the noise leaves no errors to put right");
        assert!(errors(&out) < errors(&plain), "errors {} with known bits, {} without", errors(&out), errors(&plain));
        assert!(out.iter().zip(&bits).enumerate().all(|(t, (a, b))| (t / 8) % 3 != 0 || a == b));
        // (and nothing known decodes as before)
        v.decode_known(&soft, &[], &mut out, &mut margins);
        assert_eq!(out, plain);
    }

    #[test]
    fn the_alternatives_of_a_noisy_decode_often_put_its_errors_right() {
        let mut seed = 4242u32;
        let mut uniform = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        let bits: Vec<u8> = (0..20_000).map(|_| (uniform() * 2.0) as u8).collect();
        let coded = encode(&bits);
        let soft: Vec<i8> = coded
            .iter()
            .map(|&b| {
                let n: f32 = (0..12).map(|_| uniform()).sum::<f32>() - 6.0;
                ((if b == 0 { 20.0 } else { -20.0 }) + 23.0 * n).round().clamp(-127.0, 127.0) as i8
            })
            .collect();
        let mut v = Viterbi::new();
        let (mut out, mut margins) = (Vec::new(), Vec::new());
        v.decode_reliable(&soft, &mut out, &mut margins);
        let alts = v.alternatives(400);
        assert!(alts.windows(2).all(|w| w[0].margin <= w[1].margin));
        assert!(alts.iter().all(|a| !a.flips.is_empty() && a.flips.iter().all(|&f| (f as usize) < bits.len())));
        // error events of the decode: runs of wrong bits less than 7 apart
        let wrong: Vec<u32> = (0..bits.len()).filter(|&i| out[i] != bits[i]).map(|i| i as u32).collect();
        let mut events: Vec<Vec<u32>> = Vec::new();
        for w in wrong {
            match events.last_mut() {
                Some(e) if w - e.last().unwrap() < 7 => e.push(w),
                _ => events.push(vec![w]),
            }
        }
        assert!(events.len() >= 5, "{} error events", events.len());
        let fixed = events.iter().filter(|e| alts.iter().any(|a| &a.flips == *e)).count();
        assert!(fixed * 2 >= events.len(), "{fixed} of {} error events among the alternatives", events.len());
    }

    #[test]
    fn the_wrong_bytes_are_the_least_sure_ones() {
        let mut seed = 777u32;
        let mut uniform = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        let bits: Vec<u8> = (0..40_000).map(|_| (uniform() * 2.0) as u8).collect();
        let coded = encode(&bits);
        // noise for the mother code at about 1.5 dB Eb/N0 (Es/N0 = 20^2 / (2 * 23^2)
        // over four code bits): some bytes come out wrong
        let soft: Vec<i8> = coded
            .iter()
            .map(|&b| {
                let n: f32 = (0..12).map(|_| uniform()).sum::<f32>() - 6.0;
                ((if b == 0 { 20.0 } else { -20.0 }) + 23.0 * n).round().clamp(-127.0, 127.0) as i8
            })
            .collect();
        let mut v = Viterbi::new();
        let (mut plain, mut out, mut margins) = (Vec::new(), Vec::new(), Vec::new());
        v.decode(&soft, &mut plain);
        v.decode_reliable(&soft, &mut out, &mut margins);
        assert_eq!(out, plain);
        assert_eq!(margins.len(), bits.len() / 8);
        let wrong: Vec<usize> = (0..margins.len()).filter(|&i| out[i * 8..i * 8 + 8] != bits[i * 8..i * 8 + 8]).collect();
        assert!(wrong.len() >= 10 && wrong.len() * 10 < margins.len(), "{} wrong bytes", wrong.len());
        let mut sorted = margins.clone();
        sorted.sort_unstable();
        let tenth = sorted[sorted.len() / 10];
        let caught = wrong.iter().filter(|&&i| margins[i] <= tenth).count();
        assert!(caught * 10 >= wrong.len() * 6, "{caught} of {} wrong bytes among the least sure tenth", wrong.len());
    }
}
