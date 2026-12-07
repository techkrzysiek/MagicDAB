//! Fast Information Channel decoding: depuncturing, Viterbi decoding,
//! energy dispersal and FIB CRC check.

use crate::consts::FIC_BITS;
use crate::crc::{check_crc16, pack_bits, prbs};
use crate::puncture::{fic_pattern, Pattern};
use crate::viterbi::{encode, Viterbi};
use std::collections::VecDeque;

pub const FIB_BYTES: usize = 32;

/// Received bits of a FIC block (one CIF: 3 FIBs, 2304 code bits) and of the
/// FIB in it: FIB i is coded into bits 768 i .. 768 (i + 1) (21 puncturing
/// blocks of 96 bits, the last FIB in the 3 of 92 and the tail).
const BLOCK_BITS: usize = 2304;
const FIB_CODE_BITS: usize = 768;
/// Blocks with a FIB that failed its CRC kept for combining (about 8 s in
/// mode I): a multiplexer repeats most FIBs bit for bit within seconds.
const HISTORY: usize = 320;
/// Signs of the received bits of a FIB shared with an earlier reception at
/// least this often: the same content (bits of different content agree half
/// the time, +-0.02 over a FIB; two receptions of the same at 20 % bit errors
/// each, 0.68).
const SAME_CONTENT: f32 = 0.6;
/// Earlier receptions added at most.
const PARTNERS: usize = 8;

pub struct FicDecoder {
    pattern: Pattern,
    viterbi: Viterbi,
    prbs: Vec<u8>,
    mother: Vec<i8>,
    bits: Vec<u8>,
    bytes: Vec<u8>,
    /// The FIBs of the last frame as decoded, 32 bytes each with their CRC
    /// (12 in mode I: 3 per CIF), good or not; an ETI recording writes them.
    pub raw: Vec<u8>,
    pub fib_total: u64,
    pub fib_errors: u64,
    /// Received code bits (not punctured) and those the Viterbi decoder
    /// corrected: the bit error rate of the channel before error correction.
    pub coded_bits: u64,
    pub coded_errors: u64,
    /// FIBs that failed their CRC and were decoded from the sum of their
    /// receptions (counted in fib_errors too).
    pub fib_recovered: u64,
    /// Recent blocks with a failed FIB: their received bits and which FIBs failed.
    history: VecDeque<(Vec<i8>, [bool; 3])>,
    combine: bool,
    sum: Vec<i8>,
}

impl Default for FicDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FicDecoder {
    pub fn new() -> Self {
        FicDecoder {
            pattern: fic_pattern(),
            viterbi: Viterbi::new(),
            prbs: prbs(768),
            mother: Vec::new(),
            bits: Vec::new(),
            bytes: Vec::new(),
            raw: Vec::new(),
            fib_total: 0,
            fib_errors: 0,
            coded_bits: 0,
            coded_errors: 0,
            fib_recovered: 0,
            history: VecDeque::new(),
            combine: std::env::var("MAGICDAB_FICCOMBINE").map(|v| v != "0").unwrap_or(true),
            sum: vec![0; BLOCK_BITS],
        }
    }

    /// Received bits to bytes (3 FIBs with their CRCs).
    fn decode_block(&mut self, block: &[i8]) {
        self.pattern.depuncture(block, &mut self.mother);
        self.viterbi.decode(&self.mother, &mut self.bits);
        for (b, p) in self.bits.iter_mut().zip(self.prbs.iter()) {
            *b ^= p;
        }
        pack_bits(&self.bits, &mut self.bytes);
    }

    /// FIB `fib` of a block that failed its CRC, decoded again from the sum of
    /// its earlier receptions with the same content: the bytes, if the CRC holds.
    fn recover(&mut self, block: &[i8], fib: usize) -> Option<[u8; FIB_BYTES]> {
        let range = fib * FIB_CODE_BITS..((fib + 1) * FIB_CODE_BITS).min(BLOCK_BITS);
        let mut partners: Vec<(f32, usize)> = self
            .history
            .iter()
            .enumerate()
            // (only receptions where this FIB failed too: a good one was read already)
            .filter(|(_, (_, failed))| failed[fib])
            .filter_map(|(n, (old, _))| {
                let (mut same, mut both) = (0u32, 0u32);
                for (a, b) in block[range.clone()].iter().zip(&old[range.clone()]) {
                    if *a != 0 && *b != 0 {
                        both += 1;
                        same += ((*a > 0) == (*b > 0)) as u32;
                    }
                }
                let share = same as f32 / both.max(1) as f32;
                (both > 200 && share >= SAME_CONTENT).then_some((share, n))
            })
            .collect();
        if partners.is_empty() {
            return None;
        }
        partners.sort_by(|a, b| b.0.total_cmp(&a.0));
        partners.truncate(PARTNERS);
        // all of them, then the closest one alone (one of a different content
        // spoils the sum)
        let tries: Vec<Vec<usize>> =
            if partners.len() > 1 { vec![partners.iter().map(|p| p.1).collect(), vec![partners[0].1]] } else { vec![vec![partners[0].1]] };
        for t in tries {
            // the mean of the receptions (the Viterbi decoder takes any scale),
            // over this FIB only: the others may differ
            let mut sum = std::mem::take(&mut self.sum);
            sum.copy_from_slice(block);
            let n = (t.len() + 1) as i32;
            for i in range.clone() {
                let total: i32 = block[i] as i32 + t.iter().map(|&k| self.history[k].0[i] as i32).sum::<i32>();
                sum[i] = (total / n).clamp(-127, 127) as i8;
            }
            self.decode_block(&sum);
            self.sum = sum;
            let got = &self.bytes[fib * FIB_BYTES..(fib + 1) * FIB_BYTES];
            if check_crc16(got) {
                let mut out = [0u8; FIB_BYTES];
                out.copy_from_slice(got);
                return Some(out);
            }
        }
        None
    }

    /// Decode the FIC of one frame; `on_fib` receives every FIB with a valid CRC
    /// (30 bytes of FIG data) with its FIB group (the CIF of the frame it belongs
    /// to), or None for one recovered from earlier receptions (its CIF count is
    /// an old one). Returns the number of FIBs with CRC errors.
    pub fn decode(&mut self, soft: &[i8], mut on_fib: impl FnMut(Option<usize>, &[u8])) -> usize {
        debug_assert_eq!(soft.len(), FIC_BITS);
        let mut errors = 0;
        self.raw.clear();
        for (group, block) in soft.chunks_exact(BLOCK_BITS).enumerate() {
            self.pattern.depuncture(block, &mut self.mother);
            self.viterbi.decode(&self.mother, &mut self.bits);
            // the decoded bits encoded again against the received hard decisions
            // (soft > 0 is a 0; punctured bits are 0 and not counted)
            for (&c, &s) in encode(&self.bits).iter().zip(self.mother.iter()) {
                if s != 0 {
                    self.coded_bits += 1;
                    self.coded_errors += ((s < 0) != (c == 1)) as u64;
                }
            }
            for (b, p) in self.bits.iter_mut().zip(self.prbs.iter()) {
                *b ^= p;
            }
            pack_bits(&self.bits, &mut self.bytes);
            self.raw.extend_from_slice(&self.bytes);
            let mut failed = [false; 3];
            for (i, fib) in self.bytes.chunks_exact(FIB_BYTES).enumerate() {
                self.fib_total += 1;
                if check_crc16(fib) {
                    on_fib(Some(group), &fib[..30]);
                } else {
                    self.fib_errors += 1;
                    errors += 1;
                    failed[i.min(2)] = true;
                }
            }
            // A FIB lost to errors: its earlier receptions added up (a weak
            // multiplex gives its service list and names this way).
            if self.combine && failed.contains(&true) {
                for (i, _) in failed.iter().enumerate().filter(|(_, f)| **f) {
                    if let Some(fib) = self.recover(block, i) {
                        self.fib_recovered += 1;
                        on_fib(None, &fib[..30]);
                        let at = self.raw.len() - 3 * FIB_BYTES + i * FIB_BYTES;
                        self.raw[at..at + FIB_BYTES].copy_from_slice(&fib);
                    }
                }
                if self.history.len() == HISTORY {
                    self.history.pop_front();
                }
                self.history.push_back((block.to_vec(), failed));
            }
        }
        errors
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crc::crc16_ccitt;

    /// A frame (4 blocks) of the same 3 FIBs, coded and punctured as on air,
    /// as soft bits of +-32 with Gaussian noise of `sigma` (+ = 0).
    fn noisy_frame(fibs: &[u8], sigma: f32, seed: &mut u32) -> Vec<i8> {
        let pattern = fic_pattern();
        let prbs = prbs(768);
        let bits: Vec<u8> = (0..768).map(|i| ((fibs[i / 8] >> (7 - i % 8)) & 1) ^ prbs[i]).collect();
        let coded = encode(&bits);
        let mut uniform = || {
            *seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (*seed >> 8) as f32 / (1 << 24) as f32
        };
        let mut soft = Vec::with_capacity(FIC_BITS);
        for _ in 0..4 {
            for (&c, _) in coded.iter().zip(&pattern.keep).filter(|(_, &k)| k) {
                // (the sum of 12 uniforms less 6: about Gaussian, variance 1)
                let n: f32 = (0..12).map(|_| uniform()).sum::<f32>() - 6.0;
                let v = if c == 1 { -32.0 } else { 32.0 } + sigma * n;
                soft.push(v.round().clamp(-127.0, 127.0) as i8);
            }
        }
        soft
    }

    #[test]
    fn a_fib_lost_in_every_reception_comes_from_their_sum() {
        let mut fibs = vec![0u8; 96];
        for (n, b) in fibs.iter_mut().enumerate() {
            *b = (n * 37 % 251) as u8;
        }
        for f in fibs.chunks_exact_mut(FIB_BYTES) {
            let c = crc16_ccitt(&f[..30]);
            f[30] = (c >> 8) as u8;
            f[31] = c as u8;
        }
        // about 18 % of the received bits wrong: one reception hardly ever decodes
        let run = |combine: bool| {
            let mut dec = FicDecoder::new();
            dec.combine = combine;
            let mut seed = 99u32;
            let mut good = Vec::new();
            for _ in 0..3 {
                let soft = noisy_frame(&fibs, 35.0, &mut seed);
                dec.decode(&soft, |_, f| good.push(f.to_vec()));
            }
            (good, dec.fib_recovered)
        };
        let (alone, _) = run(false);
        let (summed, recovered) = run(true);
        assert!(recovered >= 3 && summed.len() > alone.len() + 2, "alone {}, summed {} ({recovered} recovered)", alone.len(), summed.len());
        for f in &summed {
            assert!(fibs.chunks_exact(FIB_BYTES).any(|o| &o[..30] == f.as_slice()), "a FIB that was never sent");
        }
    }

    #[test]
    fn channel_bit_errors_are_counted() {
        let pattern = fic_pattern();
        let mut seed = 7u32;
        let mut soft = Vec::with_capacity(FIC_BITS);
        // the 4 blocks of a mode I frame
        for _ in 0..4 {
            let bits: Vec<u8> = (0..768)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    (seed >> 16) as u8 & 1
                })
                .collect();
            // punctured like on air, as soft bits (+ = 0)
            let coded = encode(&bits);
            soft.extend(coded.iter().zip(&pattern.keep).filter(|(_, &k)| k).map(|(&c, _)| if c == 1 { -64i8 } else { 64 }));
        }
        assert_eq!(soft.len(), FIC_BITS);
        // 30 channel bit errors spread over the frame
        for i in 0..30 {
            soft[i * 307 + 11] = -soft[i * 307 + 11];
        }
        let mut dec = FicDecoder::new();
        dec.decode(&soft, |_, _| {});
        assert_eq!(dec.coded_bits, FIC_BITS as u64);
        assert_eq!(dec.coded_errors, 30);
    }
}
