//! MSC sub-channel decoding: CIF extraction, time deinterleaving,
//! depuncturing, Viterbi decoding and energy dispersal.

use crate::consts::{CIF_BITS, CU_BITS};
use crate::crc::{pack_bits, prbs};
use crate::ensemble::Subchannel;
use crate::puncture::{subchannel_pattern, Pattern};
use crate::viterbi::Viterbi;

const INTERLEAVE_MAP: [usize; 16] = [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15];

pub struct SubchannelDecoder {
    pub subch: Subchannel,
    pattern: Pattern,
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
}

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
    pub fn push_cif(&mut self, cif: &[i8]) -> Option<&[u8]> {
        debug_assert_eq!(cif.len(), CIF_BITS);
        let start = self.subch.start as usize * CU_BITS;
        let n = self.subch.size as usize * CU_BITS;
        if start + n > cif.len() {
            return None;
        }
        let input = &cif[start..start + n];
        for i in 0..n {
            self.deinterleaved[i] = self.buffers[(self.index + INTERLEAVE_MAP[i & 15]) & 15][i];
        }
        self.buffers[self.index].copy_from_slice(input);
        self.index = (self.index + 1) & 15;
        if self.filled < 16 {
            self.filled += 1;
            return None;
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
