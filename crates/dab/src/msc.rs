//! MSC sub-channel decoding: CIF extraction, time deinterleaving,
//! depuncturing, Viterbi decoding and energy dispersal.

use crate::consts::{CIF_BITS, CU_BITS};
use crate::crc::{pack_bits, prbs};
use crate::ensemble::Subchannel;
use crate::puncture::{subchannel_pattern, Pattern};
use crate::viterbi::{encode, Viterbi};

const INTERLEAVE_MAP: [usize; 16] = [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15];

pub struct SubchannelDecoder {
    pub subch: Subchannel,
    pattern: Pattern,
    /// The soft bits of the last 16 CIFs, each as long as the sub-channel was
    /// in its CIF (a reconfiguration may have changed its size since).
    buffers: Vec<Vec<i8>>,
    index: usize,
    filled: usize,
    deinterleaved: Vec<i8>,
    mother: Vec<i8>,
    bits: Vec<u8>,
    prbs: Vec<u8>,
    viterbi: Viterbi,
    pub out: Vec<u8>,
    /// How sure the Viterbi decoder was of each byte of `out`, if asked for
    /// (`with_margins`): for erasure decoding of DAB+ superframes.
    pub margins: Vec<u16>,
    with_margins: bool,
    /// Competing decodings of a few bytes each (list Viterbi), if asked for
    /// (`set_alternatives`, with the margins): for DAB+ superframes.
    pub fixes: Vec<crate::dabplus::ByteFix>,
    with_alternatives: bool,
    /// The soft bits of the last logical frames, if asked for (`set_keep_soft`).
    pub history: SoftHistory,
    /// After a reconfiguration's switch (`relocate`, `reconfigure`): the CIFs
    /// still taken from the old place, and that place and size (CU).
    old_place: Option<(usize, u16, u16)>,
    /// After a reconfiguration's switch (`reconfigure`): the CIFs still put out
    /// as codewords of the old form, and the form after them.
    next_form: Option<(usize, Form)>,
}

/// What a codeword is: the puncturing (size and protection) and the energy
/// dispersal of its bitrate.
struct Form {
    pattern: Pattern,
    prbs: Vec<u8>,
    info: usize,
    /// Its bits in the CIFs (the sub-channel's capacity units).
    bits: usize,
}

/// The CIFs of time interleaving: a codeword comes out of the deinterleaver
/// 16 CIFs after its first bits went in.
const INTERLEAVED_CIFS: usize = 16;
/// A sub-channel that gets smaller sends its new, shorter codewords from 15
/// CIFs before the change on (EN 300 401 clause 6.5), in the capacity units it
/// still has: the first of them is complete in the CIF after the change.
const EARLY_CIFS: usize = 15;

/// Logical frames kept: a DAB+ superframe.
const SOFT_KEPT: usize = 5;

/// The soft bits of the last logical frames of a sub-channel (depunctured),
/// to decode one again with some of its bytes known: a DAB+ superframe with
/// codewords Reed-Solomon corrected and others it could not (dabplus.rs).
pub struct SoftHistory {
    frames: std::collections::VecDeque<Vec<i8>>,
    prbs: Vec<u8>,
    viterbi: Viterbi,
    bits: Vec<u8>,
    known: Vec<u8>,
    on: bool,
}

impl SoftHistory {
    /// For logical frames of `info_bits` bits.
    pub fn new(info_bits: usize) -> Self {
        SoftHistory {
            frames: std::collections::VecDeque::new(),
            prbs: prbs(info_bits),
            viterbi: Viterbi::new(),
            bits: Vec::new(),
            known: Vec::new(),
            on: false,
        }
    }

    /// The next logical frame's soft bits (mother code, with the tail).
    pub fn push(&mut self, mother: &[i8]) {
        let mut v = if self.frames.len() >= SOFT_KEPT { self.frames.pop_front().unwrap_or_default() } else { Vec::new() };
        v.clear();
        v.extend_from_slice(mother);
        self.frames.push_back(v);
    }

    /// Decode the logical frame `slot` of the last five (0: the oldest) again,
    /// the bytes of `bytes` marked in `known` taken as sure: the frame, and
    /// how sure the decoder is of each of its bytes now. False without the
    /// soft bits of five frames of this size.
    pub fn redecode(&mut self, slot: usize, bytes: &[u8], known: &[bool], out: &mut Vec<u8>, margins: &mut Vec<u16>) -> bool {
        if self.frames.len() < SOFT_KEPT || slot >= SOFT_KEPT || known.len() != bytes.len() {
            return false;
        }
        let soft = &self.frames[slot];
        let n = (soft.len() / 4).saturating_sub(6);
        if n != bytes.len() * 8 || n > self.prbs.len() {
            return false;
        }
        self.known.clear();
        self.known.resize(n, 2);
        for (p, &byte) in bytes.iter().enumerate().filter(|(p, _)| known[*p]) {
            for b in 0..8 {
                // (as the encoder got them: before the energy dispersal is taken off)
                self.known[p * 8 + b] = ((byte >> (7 - b)) & 1) ^ self.prbs[p * 8 + b];
            }
        }
        self.viterbi.decode_known(soft, &self.known, &mut self.bits, margins);
        for (b, p) in self.bits.iter_mut().zip(self.prbs.iter()) {
            *b ^= p;
        }
        pack_bits(&self.bits, out);
        true
    }
}

/// How far the closest codeword of a form is from the soft bits received: the
/// bits it has the other way round among the first `count`, each by how sure
/// the demodulator was of it.
fn misfit(viterbi: &mut Viterbi, pattern: &Pattern, soft: &[i8], count: usize) -> u32 {
    let (mut mother, mut bits) = (Vec::new(), Vec::new());
    pattern.depuncture(soft, &mut mother);
    viterbi.decode(&mother, &mut bits);
    let sent = encode(&bits).into_iter().zip(&pattern.keep).filter(|(_, &keep)| keep).map(|(bit, _)| bit == 1);
    sent.zip(&soft[..count]).filter(|(bit, &s)| *bit != (s < 0)).map(|(_, s)| s.unsigned_abs() as u32).sum()
}

/// Alternatives taken from one logical frame (the closest calls of the decoder).
const ALTERNATIVES: usize = 48;

impl SubchannelDecoder {
    pub fn new(subch: &Subchannel) -> Option<Self> {
        let pattern = subchannel_pattern(subch.protection, subch.size, subch.bitrate)?;
        let n = subch.size as usize * CU_BITS;
        let info = pattern.info_bits();
        Some(SubchannelDecoder {
            subch: subch.clone(),
            pattern,
            buffers: vec![vec![0; n]; 16],
            index: 0,
            filled: 0,
            deinterleaved: vec![0; n],
            mother: Vec::new(),
            bits: Vec::new(),
            prbs: prbs(info),
            viterbi: Viterbi::new(),
            out: Vec::new(),
            margins: Vec::new(),
            with_margins: false,
            fixes: Vec::new(),
            with_alternatives: false,
            history: SoftHistory::new(info),
            old_place: None,
            next_form: None,
        })
    }

    /// Keep the soft bits of the last logical frames (`history`), for a second
    /// decoding of DAB+ superframes.
    pub fn set_keep_soft(&mut self, on: bool) {
        if !on {
            self.history.frames.clear();
        }
        self.history.on = on;
    }

    /// Also give the competing decodings of the closest calls (with the margins).
    pub fn set_alternatives(&mut self, on: bool) {
        self.with_alternatives = on;
        if !on {
            self.fixes.clear();
        }
    }

    /// Also give the margins of the bytes (a little more work for the decoder).
    pub fn set_margins(&mut self, on: bool) {
        self.with_margins = on;
        if !on {
            self.margins.clear();
        }
    }

    /// Feed one CIF worth of soft bits (55296 values). Returns the decoded
    /// logical frame (bitrate * 3 bytes) once the deinterleaver is primed.
    /// The sub-channel moved in a reconfiguration (same size and protection) to
    /// `subch`: the next `after` CIFs are still taken from the old place, the
    /// ones after from the new one, and the decoding goes on.
    pub fn relocate(&mut self, subch: &Subchannel, after: usize) {
        if after > 0 {
            self.old_place = Some((after, self.subch.start, self.subch.size));
        }
        self.subch = subch.clone();
    }

    /// The sub-channel changed in a reconfiguration (size, protection, and
    /// maybe place) to `subch`, its time interleaving going on as the
    /// transmitter's does (EN 300 401 clause 12, annex D): its bits come from
    /// the old place for `after` more CIFs and from the new one after them;
    /// the codewords of before the change come out of the deinterleaver for
    /// 16 CIFs more, from their bits in both. Those of a sub-channel that gets
    /// smaller begin before the change (EARLY_CIFS), but not every multiplexer
    /// does that: `push_cif` finds the first one. False when the new form
    /// cannot be decoded (a new decoder then).
    pub fn reconfigure(&mut self, subch: &Subchannel, after: usize) -> bool {
        let Some(pattern) = subchannel_pattern(subch.protection, subch.size, subch.bitrate) else { return false };
        let info = pattern.info_bits();
        self.old_place = (after > 0).then_some((after, self.subch.start, self.subch.size));
        let form = Form { pattern, prbs: prbs(info), info, bits: subch.size as usize * CU_BITS };
        self.next_form = Some((after + INTERLEAVED_CIFS, form));
        self.subch = subch.clone();
        true
    }

    /// Whether the codeword just deinterleaved, of a sub-channel that gets
    /// smaller, is of the new form: the closest codeword of that form is no
    /// further from it than the closest one of the old form, over the bits
    /// both have (the old form has more of them, and more noise in them).
    fn begun(&mut self, form: &Form) -> bool {
        let soft = &self.deinterleaved;
        misfit(&mut self.viterbi, &form.pattern, soft, form.bits) <= misfit(&mut self.viterbi, &self.pattern, soft, form.bits)
    }

    /// The codewords of the new form from now on.
    fn take_form(&mut self, form: Form) {
        self.deinterleaved.resize(form.bits, 0);
        self.pattern = form.pattern;
        self.prbs = form.prbs;
        let on = self.history.on;
        self.history = SoftHistory::new(form.info);
        self.history.on = on;
    }

    pub fn push_cif(&mut self, cif: &[i8]) -> Option<&[u8]> {
        debug_assert_eq!(cif.len(), CIF_BITS);
        let (mut start, mut size) = (self.subch.start, self.subch.size);
        if let Some((left, old, old_size)) = self.old_place {
            (start, size) = (old, old_size);
            self.old_place = (left > 1).then_some((left - 1, old, old_size));
        }
        match self.next_form.take() {
            Some((0, form)) => self.take_form(form),
            Some((left, form)) => self.next_form = Some((left - 1, form)),
            None => {}
        }
        let (start, n) = (start as usize * CU_BITS, size as usize * CU_BITS);
        if start + n > cif.len() {
            return None;
        }
        let input = &cif[start..start + n];
        let out = self.deinterleaved.len();
        if self.buffers.iter().all(|b| b.len() >= out) {
            for i in 0..out {
                self.deinterleaved[i] = self.buffers[(self.index + INTERLEAVE_MAP[i & 15]) & 15][i];
            }
        } else {
            // (across a change of size: bits a CIF did not carry are erasures)
            for i in 0..out {
                self.deinterleaved[i] = self.buffers[(self.index + INTERLEAVE_MAP[i & 15]) & 15].get(i).copied().unwrap_or(0);
            }
        }
        let slot = &mut self.buffers[self.index];
        slot.clear();
        slot.extend_from_slice(input);
        self.index = (self.index + 1) & 15;
        if self.filled < 16 {
            self.filled += 1;
            return None;
        }
        if let Some((left, form)) = self.next_form.take() {
            if left < EARLY_CIFS && form.bits < out && self.begun(&form) {
                self.take_form(form);
            } else {
                self.next_form = Some((left, form));
            }
        }
        self.pattern.depuncture(&self.deinterleaved, &mut self.mother);
        if self.history.on {
            self.history.push(&self.mother);
        }
        if self.with_margins {
            self.viterbi.decode_reliable(&self.mother, &mut self.bits, &mut self.margins);
            self.fixes.clear();
            if self.with_alternatives {
                // (bit flips to byte changes: the energy dispersal flips the same bits)
                for alt in self.viterbi.alternatives(ALTERNATIVES) {
                    let mut bytes: Vec<(u32, u8)> = Vec::new();
                    for &f in &alt.flips {
                        let (b, m) = (f / 8, 0x80u8 >> (f % 8));
                        match bytes.last_mut() {
                            Some(last) if last.0 == b => last.1 |= m,
                            _ => bytes.push((b, m)),
                        }
                    }
                    self.fixes.push(crate::dabplus::ByteFix { margin: alt.margin, bytes });
                }
            }
        } else {
            self.viterbi.decode(&self.mother, &mut self.bits);
        }
        for (b, p) in self.bits.iter_mut().zip(self.prbs.iter()) {
            *b ^= p;
        }
        pack_bits(&self.bits, &mut self.out);
        Some(&self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::puncture::Protection;

    /// A sub-channel moved in a reconfiguration (the same size and protection)
    /// decodes on from its new place as if it had stayed: the time interleaving
    /// is not started anew, every logical frame comes out as before.
    #[test]
    fn a_moved_sub_channel_decodes_on() {
        let sc = Subchannel {
            id: 1,
            start: 0,
            size: 72,
            protection: Protection::Eep { option: 0, level: 2 },
            bitrate: 96,
            protection_label: "EEP 3-A".into(),
            code_rate: String::new(),
            fec_scheme: 0,
        };
        let mut stayed = SubchannelDecoder::new(&sc).unwrap();
        let mut moved = SubchannelDecoder::new(&sc).unwrap();
        let n = sc.size as usize * CU_BITS;
        let mut seed = 12345u32;
        let mut decoded = 0;
        for cif in 0..40 {
            let bits: Vec<i8> = (0..n)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    (seed >> 16) as i8
                })
                .collect();
            let mut here = vec![0i8; CIF_BITS];
            here[..n].copy_from_slice(&bits);
            // the switch at CIF 20, announced in the frame of CIFs 18..21
            let place = if cif < 20 { 0 } else { 300 * CU_BITS };
            let mut there = vec![0i8; CIF_BITS];
            there[place..place + n].copy_from_slice(&bits);
            if cif == 18 {
                moved.relocate(&Subchannel { start: 300, ..sc.clone() }, 2);
            }
            let a = stayed.push_cif(&here).map(|d| d.to_vec());
            let b = moved.push_cif(&there).map(|d| d.to_vec());
            assert_eq!(a, b, "CIF {cif}");
            decoded += a.is_some() as u32;
        }
        assert_eq!(decoded, 40 - 16);
        assert_eq!(moved.subch.start, 300);
    }

    /// EEP set A, protection level 1 to 4.
    fn eep(level: u8, start: u16, bitrate: u16) -> Subchannel {
        Subchannel {
            id: 1,
            start,
            size: bitrate / 8 * [12, 8, 6, 4][level as usize - 1],
            protection: Protection::Eep { option: 0, level: level - 1 },
            bitrate,
            protection_label: format!("EEP {level}-A"),
            code_rate: String::new(),
            fec_scheme: 0,
        }
    }

    /// Logical frame `k` of a bitrate, coded as on air (energy dispersal,
    /// convolutional code, puncturing).
    fn coded(k: usize, sc: &Subchannel) -> (Vec<u8>, Vec<u8>) {
        let bytes: Vec<u8> = (0..sc.bitrate as usize * 3).map(|i| (k * 7 + i * 13) as u8).collect();
        let pattern = subchannel_pattern(sc.protection, sc.size, sc.bitrate).unwrap();
        let bits: Vec<u8> =
            bytes.iter().flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1)).zip(prbs(pattern.info_bits())).map(|(b, p)| b ^ p).collect();
        let code: Vec<u8> = crate::viterbi::encode(&bits).iter().zip(&pattern.keep).filter(|(_, &k)| k).map(|(&c, _)| c).collect();
        assert_eq!(code.len(), sc.size as usize * CU_BITS);
        (bytes, code)
    }

    /// A transmitter that keeps the time interleaving of the sub-channel across
    /// a change at CIF 42 (EN 300 401 clause 12: bit i of CIF r is bit i of the
    /// codeword of CIF r - delay(i), or 0 where that one is shorter), its
    /// codewords of the new form from CIF `new_from`; a receiver told of the
    /// change in the frame of four CIFs with the switch, one of `one_in` bits
    /// weak and wrong. The logical frames that do not come out as they were sent.
    fn lost(before: Subchannel, after: Subchannel, new_from: usize, one_in: u32) -> Vec<usize> {
        let switch = 42;
        let frames: Vec<(Vec<u8>, Vec<u8>)> = (0..80).map(|k| coded(k, if k >= new_from { &after } else { &before })).collect();
        let mut dec = SubchannelDecoder::new(&before).unwrap();
        let mut seed = 1u32;
        let mut lost = Vec::new();
        for t in 0..80 {
            if t == switch / 4 * 4 {
                assert!(dec.reconfigure(&after, switch - t));
            }
            let place = if t >= switch { &after } else { &before };
            let mut cif = vec![0i8; CIF_BITS];
            for (i, soft) in cif[place.start as usize * CU_BITS..][..place.size as usize * CU_BITS].iter_mut().enumerate() {
                let sent = t.checked_sub(INTERLEAVE_MAP[i & 15]).and_then(|k| frames[k].1.get(i)).copied().unwrap_or(0);
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let wrong = (seed >> 8) % one_in == 0;
                *soft = if sent == 1 { -64 } else { 64 } / if wrong { -4 } else { 1 };
            }
            let out = dec.push_cif(&cif);
            if t >= 16 && out != Some(frames[t - 16].0.as_slice()) {
                lost.push(t - 16);
            }
        }
        lost
    }

    const NEVER: u32 = u32::MAX;

    #[test]
    fn a_sub_channel_that_gets_smaller_decodes_on() {
        // its new codewords 15 CIFs before the change, wherever it goes
        for (before, after) in [
            (eep(3, 100, 96), eep(3, 100, 64)),
            (eep(3, 100, 96), eep(3, 300, 64)),
            (eep(3, 192, 192), eep(3, 240, 168)),
            (eep(2, 192, 192), eep(3, 366, 168)),
            (eep(2, 0, 96), eep(4, 200, 96)),
        ] {
            let what = format!("{} {} > {} {}", before.start, before.protection_label, after.start, after.protection_label);
            assert_eq!(lost(before.clone(), after.clone(), 42 - 15, NEVER), [0; 0], "{what}");
            assert_eq!(lost(before, after, 42 - 15, 50), [0; 0], "{what}, 2 % of the bits wrong");
        }
    }

    /// A multiplexer that sends the old codewords up to the change: they come
    /// out while enough of their bits were sent, the new ones from the first.
    #[test]
    fn a_sub_channel_that_gets_smaller_late_decodes_on() {
        for to in [100, 300] {
            let lost = lost(eep(3, 100, 96), eep(3, to, 64), 42, NEVER);
            assert!(lost.iter().all(|k| (42 - 12..42).contains(k)), "{lost:?}");
        }
    }

    #[test]
    fn a_sub_channel_that_grows_and_moves_decodes_on() {
        assert_eq!(lost(eep(3, 100, 64), eep(3, 300, 96), 42, NEVER), [0; 0]);
    }
}
