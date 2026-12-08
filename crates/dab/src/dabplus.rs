//! DAB+ superframe synchronisation, Reed-Solomon correction and access unit
//! extraction (ETSI TS 102 563).

use crate::crc::{check_crc16, check_firecode};
use crate::msc::SoftHistory;
use crate::rs::ReedSolomon;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AacFormat {
    /// DAC rate: false = 32 kHz, true = 48 kHz.
    pub dac_48k: bool,
    pub sbr: bool,
    pub stereo: bool,
    pub ps: bool,
    pub mpeg_surround: u8,
}

impl AacFormat {
    pub fn sample_rate(&self) -> u32 {
        if self.dac_48k {
            48_000
        } else {
            32_000
        }
    }

    pub fn num_aus(&self) -> usize {
        match (self.dac_48k, self.sbr) {
            (false, true) => 2,
            (false, false) => 4,
            (true, true) => 3,
            (true, false) => 6,
        }
    }

    pub fn codec_name(&self) -> &'static str {
        match (self.sbr, self.ps) {
            (true, true) => "HE-AAC v2",
            (true, false) => "HE-AAC",
            _ => "AAC-LC",
        }
    }

    /// AudioSpecificConfig with 960 sample frames (implicit SBR/PS signalling).
    pub fn audio_specific_config(&self) -> [u8; 2] {
        let core_sr_index: u8 = match (self.dac_48k, self.sbr) {
            (true, true) => 6,   // 24 kHz
            (true, false) => 3,  // 48 kHz
            (false, true) => 8,  // 16 kHz
            (false, false) => 5, // 32 kHz
        };
        let channels: u8 = if self.stereo { 2 } else { 1 };
        [(2 << 3) | (core_sr_index >> 1), ((core_sr_index & 1) << 7) | (channels << 3) | 0b100]
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DabPlusStats {
    pub superframes: u64,
    pub sync_losses: u64,
    pub rs_corrected_bytes: u64,
    pub rs_corrected_bits: u64,
    pub rs_uncorrectable: u64,
    pub rs_codewords: u64,
    pub au_ok: u64,
    pub au_errors: u64,
    /// Codewords Reed-Solomon corrected only with its least sure bytes erased,
    /// and access units read from them (in au_ok).
    pub rs_erasure_codewords: u64,
    pub au_from_erasures: u64,
    /// Codewords corrected with competing decodings of the Viterbi decoder.
    pub rs_list_codewords: u64,
    /// Codewords Reed-Solomon corrected after a second Viterbi decoding with
    /// the bytes of the corrected ones known (`feedback`), and access units
    /// read only after it (in au_ok).
    pub rs_feedback_codewords: u64,
    pub au_from_feedback: u64,
}

/// A competing decoding of a few bytes of a logical frame (list Viterbi):
/// the bytes it changes (index in the frame, XOR) and how far the decoder's
/// metric put it behind the decoded bytes.
#[derive(Clone, Debug)]
pub struct ByteFix {
    pub margin: u16,
    pub bytes: Vec<(u32, u8)>,
}

/// Competing decodings tried on a failed codeword: the closest ones that touch
/// it, each alone, pairs of the closest few and the three closest together.
const LIST_CANDIDATES: usize = 10;
const LIST_PAIRS_OF: usize = 5;
/// Every access unit has bytes in every codeword of its superframe: with more
/// codewords failed than this, none comes out right however many are corrected,
/// and trying only costs time (a hopeless multiplex: 3.4 times the CPU).
const SOFT_MAX_FAILED: usize = 4;

/// Bytes of a failed codeword erased, least sure first, in turn: each try leaves
/// fewer errors correctable besides (2 e + f <= 10), and the more erased, the
/// likelier a codeword with more errors than that comes out "corrected" all
/// the same (wrongly: about 0.2 % of such words at 2 erasures, 1.5 % at 4,
/// 10 % at 6, 40 % at 8, all at 10). So 2 and 4 first, the competing decodings
/// of the Viterbi decoder next, 6 and 8 last; never 10.
const ERASE_TRIES: [usize; 2] = [2, 4];
const ERASE_LAST: [usize; 2] = [6, 8];

/// Second Viterbi decodings of a superframe at most (`feedback`): each one
/// only after the one before made more codewords correctable.
const FEEDBACK_ROUNDS: usize = 3;

/// What made a view of the superframe (for the statistics of its access units).
#[derive(Clone, Copy, PartialEq)]
enum Src {
    Plain,
    Erasures,
    Feedback,
}

pub struct AccessUnit<'a> {
    pub data: &'a [u8],
    pub crc_ok: bool,
}

pub struct SuperframeDecoder {
    frame_len: usize,
    window: Vec<u8>,
    frames: usize,
    synced: bool,
    fails: u32,
    rs: ReedSolomon,
    sf: Vec<u8>,
    /// How sure the Viterbi decoder was of each byte (window and superframe;
    /// u16::MAX: not known), and the superframe corrected with erasures.
    window_margins: Vec<u16>,
    margins: Vec<u16>,
    erased: Vec<u8>,
    /// The competing decodings of each logical frame in the window.
    window_fixes: std::collections::VecDeque<Vec<ByteFix>>,
    pub format: Option<AacFormat>,
    pub stats: DabPlusStats,
}

impl SuperframeDecoder {
    pub fn new(bitrate: u16) -> Self {
        let frame_len = bitrate as usize * 3;
        SuperframeDecoder {
            frame_len,
            window: Vec::with_capacity(frame_len * 5),
            frames: 0,
            synced: false,
            fails: 0,
            rs: ReedSolomon::new(),
            sf: vec![0; frame_len * 5],
            window_margins: Vec::with_capacity(frame_len * 5),
            margins: vec![u16::MAX; frame_len * 5],
            erased: Vec::new(),
            window_fixes: std::collections::VecDeque::new(),
            format: None,
            stats: DabPlusStats::default(),
        }
    }

    /// Codewords that failed rs_correct, corrected again in a copy of the
    /// superframe (`erased`): with their 2 or 4 least sure bytes erased, else
    /// with competing decodings of the Viterbi decoder put in (and a few
    /// erasures besides), else with 6 or 8 erased (ERASE_TRIES). False if none
    /// was (nothing known about the bytes, or none corrected). Access units are
    /// taken from the copy only where their CRC holds there and failed in the
    /// superframe.
    fn erasure_correct(&mut self, failed: &[usize], count_stats: bool) -> bool {
        let have_margins = self.margins.iter().any(|&m| m != u16::MAX);
        let have_fixes = self.window_fixes.iter().any(|f| !f.is_empty());
        if failed.is_empty() || failed.len() > SOFT_MAX_FAILED || !(have_margins || have_fixes) {
            return false;
        }
        let s = self.frame_len / 24;
        self.erased.clear();
        self.erased.extend_from_slice(&self.sf);
        // the competing decodings by codeword: (margin, [(position, XOR)])
        type Cand = (u16, Vec<(usize, u8)>);
        let mut by_cw: Vec<Vec<Cand>> = vec![Vec::new(); if have_fixes { s } else { 0 }];
        if have_fixes {
            for (slot, fixes) in self.window_fixes.iter().enumerate() {
                for fix in fixes {
                    let mut parts: Vec<(usize, Vec<(usize, u8)>)> = Vec::new();
                    for &(b, x) in &fix.bytes {
                        let p = slot * self.frame_len + b as usize;
                        if p >= 120 * s {
                            continue;
                        }
                        let (j, k) = (p % s, p / s);
                        match parts.iter_mut().find(|q| q.0 == j) {
                            Some(q) => q.1.push((k, x)),
                            None => parts.push((j, vec![(k, x)])),
                        }
                    }
                    for (j, bytes) in parts {
                        by_cw[j].push((fix.margin, bytes));
                    }
                }
            }
        }
        let mut any = false;
        let mut order: Vec<usize> = Vec::with_capacity(120);
        for &j in failed {
            let mut cw0 = [0u8; 120];
            for (k, c) in cw0.iter_mut().enumerate() {
                *c = self.erased[j + s * k];
            }
            order.clear();
            order.extend(0..120);
            order.sort_by_key(|&k| self.margins[j + s * k]);
            let mut done: Option<([u8; 120], bool)> = None;
            if have_margins {
                for f in ERASE_TRIES {
                    let mut cw = cw0;
                    if self.rs.decode_erasures(&mut cw, &order[..f]).is_some() {
                        done = Some((cw, false));
                        break;
                    }
                }
            }
            if done.is_none() && have_fixes {
                let mut cands = std::mem::take(&mut by_cw[j]);
                cands.sort_by_key(|c| c.0);
                cands.truncate(LIST_CANDIDATES);
                let mut subsets: Vec<Vec<usize>> = (0..cands.len()).map(|a| vec![a]).collect();
                let few = cands.len().min(LIST_PAIRS_OF);
                for a in 0..few {
                    for b in a + 1..few {
                        subsets.push(vec![a, b]);
                    }
                }
                if cands.len() >= 3 {
                    subsets.push(vec![0, 1, 2]);
                }
                'subsets: for subset in subsets {
                    let mut cw = cw0;
                    let mut touched = [false; 120];
                    for &c in &subset {
                        for &(k, x) in &cands[c].1 {
                            cw[k] ^= x;
                            touched[k] = true;
                        }
                    }
                    let mut tried = cw;
                    if self.rs.decode(&mut tried).is_some() {
                        done = Some((tried, true));
                        break;
                    }
                    if have_margins {
                        for f in ERASE_TRIES {
                            let erase: Vec<usize> = order.iter().copied().filter(|&k| !touched[k]).take(f).collect();
                            let mut tried = cw;
                            if self.rs.decode_erasures(&mut tried, &erase).is_some() {
                                done = Some((tried, true));
                                break 'subsets;
                            }
                        }
                    }
                }
            }
            if done.is_none() && have_margins {
                for f in ERASE_LAST {
                    let mut cw = cw0;
                    if self.rs.decode_erasures(&mut cw, &order[..f]).is_some() {
                        done = Some((cw, false));
                        break;
                    }
                }
            }
            if let Some((cw, list)) = done {
                for (k, &c) in cw.iter().enumerate() {
                    self.erased[j + s * k] = c;
                }
                if count_stats {
                    if list {
                        self.stats.rs_list_codewords += 1;
                    } else {
                        self.stats.rs_erasure_codewords += 1;
                    }
                }
                any = true;
            }
        }
        any
    }

    /// Codewords that failed rs_correct, tried again after a second Viterbi
    /// decoding of the superframe's logical frames with the bytes of the
    /// codewords that are corrected taken as sure. A codeword has every s-th
    /// byte of the superframe, and the Viterbi decoder errs in bursts of
    /// bytes: the sure bytes cut through the bursts, which leaves the other
    /// codewords fewer wrong bytes. Again while more codewords come out, up to
    /// FEEDBACK_ROUNDS times. Returns the codewords still failed, with `sf`
    /// and `margins` as decoded last; None if nothing could be decoded again
    /// (both as before).
    fn feedback(&mut self, failed: &[usize], soft: &mut SoftHistory, count_stats: bool) -> Option<Vec<usize>> {
        let s = self.frame_len / 24;
        if failed.is_empty() || failed.len() >= s {
            return None;
        }
        let mut failed = failed.to_vec();
        let mut done = false;
        let mut known = vec![false; self.frame_len];
        let (mut out, mut margins) = (Vec::new(), Vec::new());
        for _ in 0..FEEDBACK_ROUNDS {
            let mut again = self.sf.clone();
            let mut sure = self.margins.clone();
            for slot in 0..5 {
                let base = slot * self.frame_len;
                for (i, k) in known.iter_mut().enumerate() {
                    *k = !failed.contains(&((base + i) % s));
                }
                if !soft.redecode(slot, &self.sf[base..base + self.frame_len], &known, &mut out, &mut margins)
                    || out.len() != self.frame_len
                {
                    return done.then_some(failed);
                }
                for i in (0..self.frame_len).filter(|&i| !known[i]) {
                    again[base + i] = out[i];
                    sure[base + i] = margins.get(i).copied().unwrap_or(u16::MAX);
                }
            }
            let mut still = Vec::new();
            let mut cw = [0u8; 120];
            for &j in &failed {
                for (k, c) in cw.iter_mut().enumerate() {
                    *c = again[j + s * k];
                }
                if self.rs.decode(&mut cw).is_some() {
                    for (k, &c) in cw.iter().enumerate() {
                        again[j + s * k] = c;
                    }
                    if count_stats {
                        self.stats.rs_feedback_codewords += 1;
                    }
                } else {
                    still.push(j);
                }
            }
            // (also with no codeword more: the bytes decoded with the sure ones
            // around them are the better ones for the erasures to follow)
            self.sf = again;
            self.margins = sure;
            done = true;
            let more = still.len() < failed.len();
            failed = still;
            if failed.is_empty() || !more {
                break;
            }
        }
        done.then_some(failed)
    }

    /// The superframe's access units as (start, end) in a view of it whose
    /// header holds (its fire code), with the audio format; None with a
    /// header that does not.
    fn layout(&self, view: &[u8]) -> Option<(AacFormat, Vec<(usize, usize)>)> {
        if !check_firecode(view) {
            return None;
        }
        Some(Self::layout_of(&view[..11], self.frame_len))
    }

    fn layout_of(head: &[u8], frame_len: usize) -> (AacFormat, Vec<(usize, usize)>) {
        let h = head[2];
        let format =
            AacFormat { dac_48k: h & 0x40 != 0, sbr: h & 0x20 != 0, stereo: h & 0x10 != 0, ps: h & 0x08 != 0, mpeg_surround: h & 0x07 };
        let num = format.num_aus();
        let mut starts = [0usize; 7];
        starts[0] = match num {
            2 => 5,
            3 => 6,
            4 => 8,
            _ => 11,
        };
        // 12 bit AU start addresses from byte 3
        for n in 1..num {
            let bit = (n - 1) * 12;
            let byte = 3 + bit / 8;
            let v = ((head[byte] as usize) << 8) | head[byte + 1] as usize;
            starts[n] = if bit % 8 == 0 { v >> 4 } else { v & 0x0FFF };
        }
        starts[num] = frame_len / 24 * 110;
        (format, (0..num).map(|n| (starts[n], starts[n + 1])).collect())
    }

    /// Every access unit of the superframe is read (its CRC holds) in `sf` or,
    /// with `erased`, in the copy corrected with erasures.
    fn all_read(&self, erased: bool) -> bool {
        let data_len = self.frame_len / 24 * 110;
        let Some((_, aus)) = self.layout(&self.sf).or_else(|| erased.then(|| self.layout(&self.erased)).flatten()) else { return false };
        aus.iter().all(|&(a, b)| {
            a < b && b <= data_len && b - a >= 2 && (check_crc16(&self.sf[a..b]) || (erased && check_crc16(&self.erased[a..b])))
        })
    }

    fn rs_correct(&mut self, count_stats: bool) -> Vec<usize> {
        let s = self.frame_len / 24; // bitrate / 8
        let mut cw = [0u8; 120];
        let mut failed = Vec::new();
        for j in 0..s {
            for k in 0..120 {
                cw[k] = self.sf[j + s * k];
            }
            match self.rs.decode(&mut cw) {
                Some(n) => {
                    if n > 0 {
                        for k in 0..120 {
                            if count_stats {
                                self.stats.rs_corrected_bits += (self.sf[j + s * k] ^ cw[k]).count_ones() as u64;
                            }
                            self.sf[j + s * k] = cw[k];
                        }
                    }
                    if count_stats {
                        self.stats.rs_corrected_bytes += n as u64;
                    }
                }
                None => {
                    failed.push(j);
                    if count_stats {
                        self.stats.rs_uncorrectable += 1;
                    }
                }
            }
            if count_stats {
                self.stats.rs_codewords += 1;
            }
        }
        failed
    }

    /// Feed one logical frame (bitrate * 3 bytes); `on_au` receives the access
    /// units of every complete superframe.
    pub fn push(&mut self, frame: &[u8], on_au: impl FnMut(AacFormat, AccessUnit)) {
        self.push_soft(frame, None, None, None, on_au);
    }

    /// `push_soft` without competing decodings.
    pub fn push_with_margins(&mut self, frame: &[u8], margins: Option<&[u16]>, on_au: impl FnMut(AacFormat, AccessUnit)) {
        self.push_soft(frame, margins, None, None, on_au);
    }

    /// `push` with how sure the Viterbi decoder was of each byte of the frame
    /// (Viterbi::decode_reliable) and its competing decodings (list Viterbi):
    /// codewords Reed-Solomon cannot correct are tried again with their least
    /// sure bytes erased, then with the competing decodings put in. With the
    /// soft bits of the frames (`soft`, the frame just pushed its newest), what
    /// is still wrong then is decoded a second time (`feedback`).
    /// The bitrate its frames are cut for (kbit/s).
    pub fn bitrate(&self) -> u16 {
        (self.frame_len / 3) as u16
    }

    pub fn push_soft(
        &mut self,
        frame: &[u8],
        margins: Option<&[u16]>,
        fixes: Option<&[ByteFix]>,
        mut soft: Option<&mut SoftHistory>,
        mut on_au: impl FnMut(AacFormat, AccessUnit),
    ) {
        if frame.len() != self.frame_len {
            return;
        }
        if self.window.len() == 5 * self.frame_len {
            self.window.drain(..self.frame_len);
            self.window_margins.drain(..self.frame_len);
            self.window_fixes.pop_front();
        }
        self.window_fixes.push_back(fixes.map(|f| f.to_vec()).unwrap_or_default());
        self.window.extend_from_slice(frame);
        match margins {
            Some(m) if m.len() == frame.len() => self.window_margins.extend_from_slice(m),
            _ => self.window_margins.extend(std::iter::repeat_n(u16::MAX, frame.len())),
        }
        self.frames += 1;
        if self.window.len() < 5 * self.frame_len {
            return;
        }
        if self.synced && self.frames % 5 != 0 {
            return;
        }
        self.sf.copy_from_slice(&self.window);
        self.margins.copy_from_slice(&self.window_margins);
        let mut found = check_firecode(&self.sf);
        if !found {
            // errors in the header may be correctable
            let failed = self.rs_correct(false);
            found = check_firecode(&self.sf);
            if !found {
                found = self.erasure_correct(&failed, false) && check_firecode(&self.erased);
            }
            // (where the superframes are is known: the header is worth a second decoding)
            if !found && self.synced {
                if let Some(soft) = soft.as_deref_mut() {
                    if let Some(still) = self.feedback(&failed, soft, false) {
                        found = check_firecode(&self.sf) || {
                            let fixes = std::mem::take(&mut self.window_fixes);
                            let e = self.erasure_correct(&still, false) && check_firecode(&self.erased);
                            self.window_fixes = fixes;
                            e
                        };
                    }
                }
            }
        }
        if !found {
            if std::env::var("SFDEBUG").is_ok() {
                eprintln!("SF {} firecode fail synced={} frames {}", self.stats.superframes, self.synced, self.frames);
            }
            if self.synced {
                self.fails += 1;
                if self.fails > 3 {
                    self.synced = false;
                    self.stats.sync_losses += 1;
                }
            }
            if !self.synced {
                return;
            }
            // keep the superframe grid but drop this one; its access units are
            // reported as lost so the audio timeline stays continuous
            self.stats.superframes += 1;
            if let Some(f) = self.format {
                self.stats.au_errors += f.num_aus() as u64;
                for _ in 0..f.num_aus() {
                    on_au(f, AccessUnit { data: &[], crc_ok: false });
                }
            }
            return;
        }
        if !self.synced {
            self.synced = true;
            self.frames = 5;
        }
        self.fails = 0;
        self.sf.copy_from_slice(&self.window);
        self.margins.copy_from_slice(&self.window_margins);
        let failed = self.rs_correct(true);
        let mut erased = self.erasure_correct(&failed, true);
        self.stats.superframes += 1;

        // access units still not read: a second Viterbi decoding with the bytes
        // of the corrected codewords known; the superframe as it was is kept
        // beside it (what was read stays read)
        let mut before: Option<(Vec<u8>, Option<Vec<u8>>)> = None;
        if let Some(soft) = soft.filter(|_| !failed.is_empty() && !self.all_read(erased)) {
            let was = (self.sf.clone(), erased.then(|| self.erased.clone()));
            if let Some(still) = self.feedback(&failed, soft, true) {
                // (the competing decodings are of the first decoding)
                let fixes = std::mem::take(&mut self.window_fixes);
                erased = self.erasure_correct(&still, false);
                self.window_fixes = fixes;
                before = Some(was);
            }
        }
        // the views of the superframe, the earliest way of reading it first
        let mut views: Vec<(&[u8], Src)> = Vec::with_capacity(4);
        match &before {
            Some((sf0, erased0)) => {
                views.push((sf0.as_slice(), Src::Plain));
                if let Some(e) = erased0 {
                    views.push((e.as_slice(), Src::Erasures));
                }
                views.push((self.sf.as_slice(), Src::Feedback));
                if erased {
                    views.push((self.erased.as_slice(), Src::Feedback));
                }
            }
            None => {
                views.push((self.sf.as_slice(), Src::Plain));
                if erased {
                    views.push((self.erased.as_slice(), Src::Erasures));
                }
            }
        }

        // the header as corrected (the first view it holds in), else as received
        let frame_len = self.frame_len;
        let (format, aus) = views
            .iter()
            .find(|v| check_firecode(v.0))
            .map(|v| Self::layout_of(&v.0[..11], frame_len))
            .unwrap_or_else(|| Self::layout_of(&self.window[..11], frame_len));
        self.format = Some(format);
        let data_len = frame_len / 24 * 110;
        for (n, &(a, b)) in aus.iter().enumerate() {
            if a >= b || b > data_len || b - a < 2 {
                self.stats.au_errors += 1;
                on_au(format, AccessUnit { data: &[], crc_ok: false });
                continue;
            }
            // (an access unit right in an earlier view stays: erasures and the
            // second decoding may also have spoilt some of its bytes)
            let read = views.iter().find(|v| check_crc16(&v.0[a..b]));
            let (au, ok) = match read {
                Some(&(view, src)) => {
                    match src {
                        Src::Plain => {}
                        Src::Erasures => self.stats.au_from_erasures += 1,
                        Src::Feedback => self.stats.au_from_feedback += 1,
                    }
                    (&view[a..b], true)
                }
                None => (&self.sf[a..b], false),
            };
            if !ok && std::env::var("SFDEBUG").is_ok() {
                eprintln!("SF {} AU {} CRC error (frames {})", self.stats.superframes, n, self.frames);
            }
            if ok {
                self.stats.au_ok += 1;
            } else {
                self.stats.au_errors += 1;
            }
            on_au(format, AccessUnit { data: &au[..au.len() - 2], crc_ok: ok });
        }
    }

    pub fn is_synced(&self) -> bool {
        self.synced
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crc::{crc16_ccitt, firecode};

    /// A superframe of 32 kbit/s (5 x 96 bytes): HE-AAC, two access units with
    /// their CRCs, the fire code and the Reed-Solomon parity of its 4 codewords.
    fn superframe() -> Vec<u8> {
        let mut sf = vec![0u8; 480];
        for (i, b) in sf.iter_mut().enumerate().take(440).skip(5) {
            *b = (i * 73 % 251) as u8;
        }
        sf[2] = 0x30; // 32 kHz, SBR, stereo
        sf[3] = (220 >> 4) as u8; // second access unit at 220
        sf[4] = ((220 & 0xF) << 4) as u8;
        for (a, b) in [(5, 220), (220, 440)] {
            let c = crc16_ccitt(&sf[a..b - 2]);
            sf[b - 2] = (c >> 8) as u8;
            sf[b - 1] = c as u8;
        }
        let f = firecode(&sf[2..11]);
        sf[0] = (f >> 8) as u8;
        sf[1] = f as u8;
        let rs = ReedSolomon::new();
        for j in 0..4 {
            let mut cw = [0u8; 120];
            for k in 0..110 {
                cw[k] = sf[j + 4 * k];
            }
            rs.encode(&mut cw);
            for k in 110..120 {
                sf[j + 4 * k] = cw[k];
            }
        }
        sf
    }

    #[test]
    fn a_codeword_past_reed_solomon_is_read_with_its_least_sure_bytes_erased() {
        let sf = superframe();
        // 7 wrong bytes in one codeword: 2 more than Reed-Solomon corrects alone
        let hit = [20usize, 30, 40, 60, 70, 90, 100].map(|k| 1 + 4 * k);
        let mut bad = sf.clone();
        for &i in &hit {
            bad[i] ^= 0xA5;
        }
        let mut margins = vec![1000u16; bad.len()];
        for &i in &hit {
            margins[i] = 3;
        }
        // (and a right byte the decoder was unsure of)
        margins[1 + 4 * 5] = 4;
        let run = |m: Option<&[u16]>| {
            let mut d = SuperframeDecoder::new(32);
            let mut got = Vec::new();
            for f in 0..5 {
                d.push_with_margins(&bad[f * 96..(f + 1) * 96], m.map(|m| &m[f * 96..(f + 1) * 96]), |_, au| {
                    got.push((au.crc_ok, au.data.to_vec()))
                });
            }
            (got, d.stats)
        };
        let (plain, _) = run(None);
        assert_eq!(plain.len(), 2);
        assert!(plain.iter().all(|(ok, _)| !ok));
        let (fixed, stats) = run(Some(&margins));
        assert_eq!(fixed.len(), 2);
        assert!(fixed.iter().all(|(ok, _)| *ok));
        assert_eq!(fixed[0].1, sf[5..218]);
        assert_eq!(fixed[1].1, sf[220..438]);
        assert_eq!((stats.rs_erasure_codewords, stats.au_from_erasures), (1, 2));
    }

    #[test]
    fn a_codeword_past_erasures_is_read_with_competing_decodings_put_in() {
        let sf = superframe();
        // 8 wrong bytes in codeword 1 (sf index 1 + 4 k), none of them less sure
        // than the others: erasures alone do not find them
        let ks = [20usize, 22, 30, 40, 60, 70, 80, 90];
        let mut bad = sf.clone();
        for &k in &ks {
            bad[1 + 4 * k] ^= 0x5A;
        }
        let margins = vec![1000u16; bad.len()];
        // competing decodings by frame: two right ones (two wrong bytes each)
        // and decoys, closer calls than some of the right ones
        let at = |p: usize| (p % 96) as u32;
        let mut fixes: Vec<Vec<ByteFix>> = vec![Vec::new(); 5];
        fixes[0].push(ByteFix { margin: 7, bytes: vec![(at(81), 0x5A), (at(89), 0x5A)] });
        fixes[1].push(ByteFix { margin: 8, bytes: vec![(at(121), 0x5A), (at(161), 0x5A)] });
        fixes[2].push(ByteFix { margin: 5, bytes: vec![(at(201), 0x11)] });
        fixes[3].push(ByteFix { margin: 6, bytes: vec![(at(305), 0x22)] });
        fixes[4].push(ByteFix { margin: 30, bytes: vec![(at(405), 0x33)] });
        fixes[4].push(ByteFix { margin: 31, bytes: vec![(at(409), 0x44)] });
        let run = |with: bool| {
            let mut d = SuperframeDecoder::new(32);
            let mut got = Vec::new();
            for f in 0..5 {
                let fx = with.then_some(fixes[f].as_slice());
                d.push_soft(&bad[f * 96..(f + 1) * 96], Some(&margins[f * 96..(f + 1) * 96]), fx, None, |_, au| {
                    got.push((au.crc_ok, au.data.to_vec()))
                });
            }
            (got, d.stats)
        };
        let (plain, _) = run(false);
        assert!(plain.iter().all(|(ok, _)| !ok));
        let (fixed, stats) = run(true);
        assert!(fixed.iter().all(|(ok, _)| *ok), "{stats:?}");
        assert_eq!(fixed[0].1, sf[5..218]);
        assert_eq!(fixed[1].1, sf[220..438]);
        assert_eq!(stats.rs_list_codewords, 1);
    }

    /// The soft bits of a logical frame as received: the frame with its energy
    /// dispersal, encoded with the mother code, noise of deviation `sigma`
    /// added to the +-32 of its bits.
    fn received(frame: &[u8], sigma: f32, seed: &mut u32) -> Vec<i8> {
        let prbs = crate::crc::prbs(frame.len() * 8);
        let bits: Vec<u8> = frame.iter().flat_map(|&b| (0..8).map(move |i| (b >> (7 - i)) & 1)).zip(&prbs).map(|(b, p)| b ^ p).collect();
        crate::viterbi::encode(&bits)
            .iter()
            .map(|&c| {
                // (four uniform numbers added: near enough to Gaussian)
                let mut n = 0f32;
                for _ in 0..4 {
                    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    n += (*seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5;
                }
                let level = if c == 0 { 32.0 } else { -32.0 };
                (level + n * 3f32.sqrt() * sigma).round().clamp(-127.0, 127.0) as i8
            })
            .collect()
    }

    /// `count` superframes received with noise: the access units read (two in
    /// each) without and with the second decoding, and the statistics of the latter.
    fn read_with_noise(sigma: f32, count: usize) -> (usize, usize, DabPlusStats) {
        let sf = superframe();
        let mut seed = 2024u32;
        let mut v = crate::viterbi::Viterbi::new();
        let (mut plain, mut again) = (SuperframeDecoder::new(32), SuperframeDecoder::new(32));
        let mut history = SoftHistory::new(96 * 8);
        let prbs = crate::crc::prbs(96 * 8);
        let (mut a, mut b) = (0usize, 0usize);
        // (the first one clean: both decoders know where the superframes are)
        for n in 0..=count {
            for f in 0..5 {
                let soft = received(&sf[f * 96..(f + 1) * 96], if n == 0 { 0.0 } else { sigma }, &mut seed);
                let (mut bits, mut margins) = (Vec::new(), Vec::new());
                v.decode_reliable(&soft, &mut bits, &mut margins);
                for (x, p) in bits.iter_mut().zip(&prbs) {
                    *x ^= p;
                }
                let mut frame = Vec::new();
                crate::crc::pack_bits(&bits, &mut frame);
                history.push(&soft);
                let counted = (n > 0) as usize;
                plain.push_soft(&frame, Some(&margins), None, None, |_, au| a += counted * au.crc_ok as usize);
                again.push_soft(&frame, Some(&margins), None, Some(&mut history), |_, au| b += counted * au.crc_ok as usize);
            }
        }
        (a, b, again.stats)
    }

    /// Superframes at the edge of reception (some codewords corrected, others
    /// not): the second Viterbi decoding with the corrected codewords' bytes
    /// known reads access units the first one with erasures does not, and
    /// loses none of those.
    #[test]
    fn a_second_decoding_with_the_corrected_codewords_known_reads_more() {
        let mut table = Vec::new();
        let (mut all_a, mut all_b, mut fed) = (0, 0, 0);
        for sigma in [36.0f32, 38.0, 40.0, 42.0, 44.0, 46.0] {
            let (a, b, st) = read_with_noise(sigma, 150);
            assert!(b >= a, "noise {sigma}: {b} access units with the second decoding, {a} without");
            table.push(format!(
                "noise {sigma}: {a} -> {b} of 300 ({} from the second decoding, {} codewords)",
                st.au_from_feedback, st.rs_feedback_codewords
            ));
            all_a += a;
            all_b += b;
            fed += st.au_from_feedback;
        }
        println!("{}", table.join("\n"));
        assert!(all_b > all_a && fed > 0, "nothing gained:\n{}", table.join("\n"));
    }

    #[test]
    fn a_clean_superframe_is_read_as_before() {
        let sf = superframe();
        let mut d = SuperframeDecoder::new(32);
        let mut got = Vec::new();
        for f in 0..5 {
            d.push(&sf[f * 96..(f + 1) * 96], |_, au| got.push(au.crc_ok));
        }
        assert_eq!(got, [true, true]);
        assert_eq!(d.stats.rs_uncorrectable, 0);
    }
}
