//! Whether a TII code comes from one transmitter or is made of two others.
//!
//! Two transmitters on one comb light up to eight of its groups. Where they
//! share a group their carriers add up by phase, and at opposite phases they
//! cancel: four groups may remain that are the pattern of a third main
//! identifier nobody sends. So a code counts only when nothing but its
//! transmitter makes what is on the comb, by one of these:
//!
//! - One signal is in the groups of the code only and is most of the comb. What
//!   a transmitter sends goes together from frame to frame, however its echoes
//!   are, and two others leave some of theirs in the other four groups.
//! - The groups of the code have power, each of them, and the others have none.
//! - The code, alone or with one other main identifier, explains the phases over
//!   the whole comb, and nothing without it comes near. The carriers of one
//!   transmitter, 1.5 MHz apart, turn with frequency by its delay alone.
//!   Several far echoes leave much of it unexplained: with the other groups dim
//!   less will do, as two others would have to cancel in all of them.
//!
//! That takes a while (tens of milliseconds, more on a small computer), so it is
//! done on a thread of its own.

use crate::consts::{prs_phase_quadrant, T_U};
use crate::tii::tii_pattern;
use crate::tiibend::{left_out, median, Bend, Bent};
use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;

/// Frames with codes kept (about 75 s): a weak code takes that many.
const FRAMES: usize = 384;
/// Frames with codes a comb is judged from at least.
const ENOUGH: usize = 8;
/// The frames a next one is put to the delay of.
const BEFORE: usize = 32;
/// From one frame to the next a delay moves as the window does, but for less than
/// this (steps). A pattern with every other group only has two delays that explain
/// it alike, 21 samples apart, half a turn between the groups next to each other:
/// the one near where it should be counts when it explains this much of the best.
const NEAR: f32 = 16.0;
const ALIKE: f32 = 0.8;
/// A frame with less than this at its best delay (over the noise of a carrier)
/// does not tell it: noise has as much somewhere. It gets the one it should have.
const TOLD: f32 = 20.0;
/// Carriers of the four blocks (both of each pair).
const CARRIERS: usize = 4 * 384;
const STARTS: [i32; 4] = [-768, -384, 1, 385];
/// Delays are looked at in steps of half a sample.
const STEPS: usize = 2 * T_U;
/// The delays looked at, from the strongest transmitter's (samples).
const DELAYS: i32 = 700;
/// The best delays of each pattern, and how far apart (steps).
const PEAKS: usize = 5;
const APART: i32 = 4;
/// The strongest of them, any pattern, to which the best second one is looked for.
const FIRST: usize = 32;
/// The pairs of each kind looked at closer, and the echo of each transmitter
/// (steps to both sides of its delay).
const CLOSER: usize = 4;
const ECHO: f32 = 2.0;
/// A moment has this much power in its frames together (over the noise of a
/// carrier), this many frames at least, and there are so many of them.
const MOMENT: f32 = 64.0;
const MOMENT_MIN: usize = 4;
const MOMENTS: usize = 6;
/// A signal is in the groups of a code only when what it has outside of them is
/// this many times what noise makes there or less (and as much as leaks there from
/// a strong one), and noise makes less than `HIDES` of it. It has to be this part
/// of the comb.
const INSIDE: f32 = 1.4;
const LEAKS: f32 = 0.001;
const HIDES: f32 = 0.04;
const MOST: f32 = 0.6;
/// The other groups are dark when the strongest of them, and twice what noise
/// makes, has less than this of the weakest group of the code.
const DARK: f32 = 0.1;
/// The code explains the comb when it does this much of it, this much more than
/// anything without it, and this part of what the best without it leaves.
const EXPLAINED: f32 = 0.6;
const CLEAR: f32 = 0.04;
const LEFT: f32 = 0.45;
/// With less than this in the strongest of the other groups the code needs to
/// explain so much, and this part of what the best without it leaves. Of 1.3 million
/// simulated combs of two and three transmitters 21 make a code that passes without
/// this rule, 27 with it.
const DIM: f32 = 0.3;
const DIM_EXPLAINED: f32 = 0.5;
const DIM_LEFT: f32 = 0.15;
/// Signals on a comb looked at, and how far over the most that noise makes.
const SIGNALS: usize = 8;
const OVER: f32 = 1.15;
/// A code counts once so many looks at it said so, for so many null symbols
/// (about 6 minutes): a transmitter's echoes move, and with them how clear it is.
const LOOKS: usize = 2;
const CERTAIN_FOR: usize = 4096;
/// Until then it is looked at with every result up to so many frames, then again
/// after so many null symbols; one look short of it, after so many more frames.
const OFTEN: usize = 64;
const AGAIN: usize = 32;
const MORE: usize = 4;
/// The noise of the energy two rays explain, of all pairs, in the noise of a
/// carrier over the root of the frames.
const UNSURE: f32 = 4.0;

/// What the stronger codes make of themselves on the carriers of a weaker one
/// (`tiibend`) is looked at in the last frames, so many put together at a time.
const PARTS: usize = 4;
const PART: usize = 8;
/// Codes down to this far under the strongest one have a part in it, so many of
/// them at most.
const TAKES_PART: f32 = 0.003;
const TAKEN: usize = 12;
/// They are taken in so many rounds, in each the ones down to this far under the
/// strongest of them: what two make together is further down.
const ROUNDS: usize = 5;
const TOGETHER: f32 = 0.4;
/// What has this much of the strongest code on a comb without a code has a part too.
const NO_CODE: f32 = 0.02;
/// A code is made by them when they explain this much of its power, and most of what
/// a transmitter does (its carriers with the phases of the phase reference symbol, at
/// one delay; the same code moved by a comb or more can have them too). Measured: they
/// explain 0.48 and more of what is made, 0.98 of what its phases do or more; at most
/// 0.2 of a transmitter's in most places, 0.48 of one with the main identifier of the
/// strong one, there 0.55 of what its phases do (0.74 where something is made on its
/// carriers too). Over so many results (the frames a result is summed over). Once all
/// codes were looked at it is worked out every so many results.
const MADE: f32 = 0.3;
const BY_PHASE: f32 = 0.85;
const RESULTS: usize = 64;
/// So much of a code's power goes with the phases of the phase reference symbol, at one
/// delay, or it is no transmitter's (`TiiMix::in_phase`): 0.16 for noise.
const IN_PHASE: f32 = 0.3;
/// A code's power stands clear in the frames of a look (over the noise of a carrier).
const CLEAR_HERE: f32 = 0.8;
const MADE_AGAIN: usize = 8;

/// The carriers of one null symbol, block by block, over their noise.
struct Symbol {
    carriers: Vec<Complex32>,
    /// Where its window began (samples).
    place: f64,
    /// The delay of the strongest code (steps), once it was looked for.
    delay: Option<i32>,
}

/// What tells whether a code is a transmitter's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    /// The part of the comb that is a signal in the groups of the code only.
    pub inside: f32,
    /// The power of the strongest group outside of the code, over that of the
    /// weakest inside.
    pub outside: f32,
    /// The part of the comb's energy that is explained by the code (alone, with a
    /// second path or with another main identifier) and by the best without it.
    /// None where the ones above are enough.
    pub with: f32,
    pub without: f32,
    /// What the parts come out by with noise alone, about.
    pub unsure: f32,
    /// The energy per carrier over its noise, and the frames looked at.
    pub power: f32,
    pub frames: usize,
}

impl Fit {
    /// Whether nothing but its transmitter makes the code.
    pub fn certain(&self) -> bool {
        // (the parts of a comb with less noise than the others come out over the whole of it:
        // left so, the best without the code left less than nothing to explain, and any that
        // did a little more passed)
        let whole = self.with.max(1.0);
        let (with, without) = (self.with / whole, self.without / whole);
        let more = with - without - self.unsure / whole;
        let explains = |least: f32, left: f32| with >= least && more >= CLEAR && more >= left * (1.0 - without);
        self.inside >= MOST || self.outside <= DARK || explains(EXPLAINED, LEFT) || self.outside <= DIM && explains(DIM_EXPLAINED, DIM_LEFT)
    }
}

/// What was found of a code.
struct Verdict {
    code: (u8, u8),
    /// The looks that were certain of it, and when the last one was.
    certain: usize,
    since: usize,
    /// The frames of the last look, and when that was.
    frames: usize,
    at: usize,
}

/// A code looked at on a thread of its own.
struct Looking {
    code: (u8, u8),
    frames: usize,
    at: usize,
    thread: JoinHandle<Option<Fit>>,
}

/// Some null symbols put together by the strongest code, and each of them.
struct Part {
    sum: Vec<Complex32>,
    symbols: Vec<Vec<Complex32>>,
}

/// A code beside stronger ones: how much of its power they explain, and how much a
/// transmitter does.
#[derive(Clone, Copy)]
struct Beside {
    code: (u8, u8),
    made: f32,
    sent: f32,
}

impl Beside {
    fn is_sent(&self) -> bool {
        self.made < MADE.max(BY_PHASE * self.sent)
    }
}

/// What was found of the codes of a result beside the stronger ones.
struct Made {
    /// The result it was worked out after (`TiiMix::results`).
    result: usize,
    /// The frames looked at.
    frames: usize,
    codes: Vec<Beside>,
    /// The carriers off their bins (parts of the spacing) and the variance of it,
    /// where nothing else looks like it.
    offset: Option<(f32, f32)>,
}

pub struct TiiMix {
    /// What was made in the last results, and what is worked out for the next.
    made: VecDeque<Made>,
    making: Option<JoinHandle<Made>>,
    results: usize,
    /// The frames started again: another look, whenever the last one was.
    again: bool,
    /// The codes of the last look.
    asked: Vec<(u8, u8)>,
    symbols: [VecDeque<Symbol>; 2],
    /// Parity of the frames with codes.
    parity: usize,
    /// Null symbols so far.
    seen: usize,
    verdicts: Vec<Verdict>,
    /// The codes of the last result.
    codes: Vec<(u8, u8)>,
    /// The ones to look at, one at a time (`work`).
    queue: VecDeque<(u8, u8)>,
    looking: Option<Looking>,
    /// How much each carrier counts, and what it lacks of the noise then (`weigh`).
    weights: Vec<f32>,
    lacks: Vec<f32>,
    tables: Arc<Tables>,
}

struct Tables {
    /// exp(2j pi n / STEPS)
    turns: Vec<Complex32>,
    /// The phase reference symbol on each carrier, taken off.
    prs: Vec<Complex32>,
    fft: Arc<dyn Fft<f32>>,
    bend: Bend,
}

impl Tables {
    fn new() -> Self {
        Tables {
            turns: (0..STEPS).map(|n| Complex32::from_polar(1.0, (2.0 * std::f64::consts::PI * n as f64 / STEPS as f64) as f32)).collect(),
            prs: STARTS.iter().flat_map(|&s| s..s + 384).map(|k| Complex32::new(0.0, -1.0).powi(prs_phase_quadrant(k))).collect(),
            fft: FftPlanner::new().plan_fft_inverse(STEPS),
            bend: Bend::new(STARTS.iter().flat_map(|&s| s..s + 384)),
        }
    }

    /// The power (of a carrier) of a code that follows the phase reference symbol at
    /// its best delay; `pairs` are the first carriers of its pairs. The second ones
    /// have the phase of the first or of their own.
    fn follows(&self, y: &[Complex32], pairs: &[usize]) -> f32 {
        let all: f32 = pairs.iter().map(|&i| y[i].norm_sqr() + y[i + 1].norm_sqr()).sum();
        let mut best = 0.0f32;
        for own in [0, 1] {
            let mut z = vec![Complex32::new(0.0, 0.0); STEPS];
            for &i in pairs {
                let k = STARTS[i / 384] + (i % 384) as i32;
                z[k.rem_euclid(STEPS as i32) as usize] = y[i] * self.prs[i];
                z[(k + 1).rem_euclid(STEPS as i32) as usize] = y[i + 1] * self.prs[i + own];
            }
            self.fft.process(&mut z);
            best = z.iter().map(|z| z.norm_sqr()).fold(best, f32::max);
        }
        // (the carriers' own power comes out at any delay)
        let n = 2.0 * pairs.len() as f32;
        (best - all) / (n * (n - 1.0))
    }

    fn turn(&self, n: i32) -> Complex32 {
        self.turns[n.rem_euclid(STEPS as i32) as usize]
    }
}

/// Whether a result waits for what is looked at: a recording read faster than it
/// was sent (`MAGICDAB_TIIWAIT`), a test. A receiver never does.
fn waits() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    cfg!(test) || *V.get_or_init(|| std::env::var("MAGICDAB_TIIWAIT").is_ok_and(|v| v != "0"))
}

/// The carriers of a comb: the first of each pair, group by group for each
/// block, then the second ones. As (index in `Symbol::carriers`, carrier, group).
fn comb_carriers(sub: u8) -> Vec<(usize, i32, usize)> {
    let mut v = Vec::with_capacity(64);
    for second in 0..2 {
        for (b, start) in STARTS.iter().enumerate() {
            for g in 0..8 {
                let i = 2 * sub as usize + 48 * g + second;
                v.push((384 * b + i, start + i as i32, g));
            }
        }
    }
    v
}

fn groups(main: u8) -> [bool; 8] {
    let p = tii_pattern(main);
    std::array::from_fn(|g| p & (0x80 >> g) != 0)
}

impl Default for TiiMix {
    fn default() -> Self {
        Self::new()
    }
}

impl TiiMix {
    pub fn new() -> Self {
        TiiMix {
            made: VecDeque::new(),
            making: None,
            results: 0,
            again: false,
            asked: Vec::new(),
            symbols: [VecDeque::new(), VecDeque::new()],
            parity: 0,
            seen: 0,
            verdicts: Vec::new(),
            codes: Vec::new(),
            queue: VecDeque::new(),
            looking: None,
            weights: vec![1.0; CARRIERS],
            lacks: vec![0.0; CARRIERS],
            tables: Arc::new(Tables::new()),
        }
    }

    /// How much each carrier counts, block by block, and what it lacks of the noise then:
    /// less where one stands that no transmitter sends.
    pub fn weigh(&mut self, carriers: Vec<(f32, f32)>) {
        (self.weights, self.lacks) = carriers.into_iter().unzip();
    }

    /// Another signal: nothing of what was seen counts.
    pub fn restart(&mut self) {
        self.clear();
        self.made.clear();
        self.verdicts.clear();
        self.looking = None;
    }

    /// The frames so far do not go with the next ones.
    pub fn clear(&mut self) {
        self.symbols.iter_mut().for_each(VecDeque::clear);
        self.codes.clear();
        self.queue.clear();
        self.making = None;
        self.again = true;
    }

    /// The looks at a code beside the stronger ones, put together. None until there was one.
    fn looks(&self, code: (u8, u8)) -> Option<Beside> {
        // (each look counts by its frames, not by the power: the gain changes that)
        let looks = self.made.iter().flat_map(|m| m.codes.iter().map(|b| (m.frames as f32, b))).filter(|(_, b)| b.code == code);
        let sum = looks.fold((0.0, Beside { code, made: 0.0, sent: 0.0 }), |(n, a), (w, b)| {
            (n + w, Beside { code, made: a.made + w * b.made, sent: a.sent + w * b.sent })
        });
        (sum.0 > 0.0).then_some(Beside { code, made: sum.1.made / sum.0, sent: sum.1.sent / sum.0 })
    }

    /// Whether a code is a transmitter's own, not made by the stronger ones. None
    /// until it was looked at.
    pub fn sent(&self, code: (u8, u8)) -> Option<bool> {
        self.looks(code).map(|l| l.is_sent())
    }

    /// Whether the carriers of a code have the phases a transmitter gives them.
    pub fn in_phase(&self, code: (u8, u8)) -> bool {
        self.looks(code).is_some_and(|l| l.sent >= IN_PHASE)
    }

    /// Takes what was made in the frames before, once it is worked out. Gives how far
    /// the carriers lie off their bins (parts of the spacing), and the variance of
    /// that, when it was found.
    pub fn collect(&mut self) -> Option<(f32, f32)> {
        let made = self.making.take_if(|m| waits() || m.is_finished())?.join().ok()?;
        let offset = made.offset;
        self.made.push_back(made);
        offset
    }

    /// Starts to work out what the codes of a result (the strongest first, with
    /// their power over its) make of themselves, after `judge`.
    pub fn make(&mut self, codes: &[(u8, u8, f32)]) {
        self.results += 1;
        while self.made.front().is_some_and(|m| m.result + RESULTS < self.results) {
            self.made.pop_front();
        }
        // (sooner with few frames so far)
        let lately =
            !self.again && self.made.back().is_some_and(|m| self.results < m.result + (m.frames * MADE_AGAIN / (PARTS * PART)).max(1));
        // (a code not looked at yet: at once, a faint one that gave nothing in a while)
        let soon = self.made.back().is_some_and(|m| self.results < m.result + MADE_AGAIN / 2);
        let waits = |c: &(u8, u8, f32)| self.sent((c.0, c.1)).is_none() && !(soon && self.asked.contains(&(c.0, c.1)));
        if codes.is_empty() || self.making.is_some() || lately && !codes.iter().any(waits) {
            return;
        }
        let parts = self.parts(codes[0].0, codes[0].1);
        if parts.is_empty() {
            return;
        }
        self.again = false;
        self.asked = codes.iter().map(|c| (c.0, c.1)).collect();
        let (codes, tables, result) = (codes.to_vec(), self.tables.clone(), self.results);
        self.making = std::thread::Builder::new().name("tii".into()).spawn(move || Made { result, ..made(&tables, &parts, &codes) }).ok();
    }

    /// The last frames with codes, some at a time put together by the strongest
    /// code: all carriers.
    fn parts(&self, main: u8, sub: u8) -> Vec<Part> {
        let lit = groups(main);
        let comb: Vec<usize> = comb_carriers(sub).into_iter().filter(|c| lit[c.2]).map(|c| c.0).collect();
        let carrier: Vec<i32> = STARTS.iter().flat_map(|&s| s..s + 384).collect();
        let last: Vec<&Symbol> = self.symbols[self.parity].iter().rev().take(PARTS * PART).filter(|s| s.delay.is_some()).collect();
        last.chunks(PART)
            .filter(|c| c.len() == PART || last.len() < PART)
            .map(|part| {
                let mut sum = vec![Complex32::new(0.0, 0.0); CARRIERS];
                let mut symbols = Vec::with_capacity(part.len());
                // (to the place of the first one, not to the delay itself: the time
                // of the window goes round with it, and the fit looks over it)
                let first = part[0].delay.unwrap_or(0);
                for s in part {
                    let d = s.delay.unwrap_or(0) - first;
                    let counted = s.carriers.iter().zip(&self.weights).map(|(c, w)| c * w);
                    let mut y: Vec<Complex32> = counted.zip(&carrier).map(|(c, &k)| c * self.tables.turn(k * d)).collect();
                    let by: Complex32 = comb.iter().map(|&i| y[i].conj() * sum[i]).sum();
                    let phase = if by.norm() > 0.0 { by / by.norm() } else { Complex32::new(1.0, 0.0) };
                    y.iter_mut().zip(&mut sum).for_each(|(y, s)| {
                        *y *= phase;
                        *s += *y;
                    });
                    symbols.push(y);
                }
                Part { sum, symbols }
            })
            .collect()
    }

    /// Keeps a null symbol (its FFT, the carriers on their bins); `weight` is one
    /// over its noise power, `place` where its window began against the sender's
    /// frames (samples).
    pub fn push(&mut self, parity: usize, null_fft: &[Complex32], weight: f32, place: f64) {
        self.seen += 1;
        let w = weight.sqrt();
        let mut carriers = Vec::with_capacity(CARRIERS);
        for &s in &STARTS {
            let k = s.rem_euclid(T_U as i32) as usize;
            carriers.extend(null_fft[k..k + 384].iter().map(|c| c * w));
        }
        let q = &mut self.symbols[parity];
        if q.len() == FRAMES {
            q.pop_front();
        }
        q.push_back(Symbol { carriers, place, delay: None });
    }

    /// A result: the codes found, the strongest first, in the frames of
    /// `parity`. Which of them are certain; one not looked at enough yet is not,
    /// `work` looks at it.
    pub fn judge(&mut self, parity: usize, codes: &[(u8, u8)]) -> Vec<bool> {
        let Some(&strongest) = codes.first() else { return Vec::new() };
        self.parity = parity;
        self.settle(strongest);
        self.looked();
        self.queue.clear();
        self.codes = codes.to_vec();
        let frames = self.symbols[parity].len();
        codes
            .iter()
            .map(|&code| {
                let known = self.verdicts.iter().find(|v| v.code == code);
                let certain = known.is_some_and(|v| v.certain >= LOOKS && self.seen < v.since + CERTAIN_FOR);
                // (again with twice the frames, then when all of them are new)
                let due = known.is_none_or(|v| {
                    frames >= 2 * v.frames || self.seen >= v.at + 2 * FRAMES || !certain && (v.frames < OFTEN || self.seen >= v.at + AGAIN)
                });
                if due && self.looking.as_ref().is_none_or(|l| l.code != code) {
                    self.queue.push_back(code);
                }
                certain
            })
            .collect()
    }

    /// Starts on the next code waiting, when the one before is done: between two
    /// results, a code at a time.
    pub fn work(&mut self) {
        self.looked();
        if self.looking.is_some() {
            return;
        }
        let Some(code) = self.queue.pop_front().or_else(|| self.nearly()) else { return };
        let Some(case) = self.case(code) else { return };
        let frames = case.frames.len();
        // (no thread to be had: it is looked at with a later result)
        if let Ok(thread) = std::thread::Builder::new().name("tii".into()).spawn(move || case.fit()) {
            self.looking = Some(Looking { code, frames, at: self.seen, thread });
        }
    }

    /// A code of the last result one look short of certain, once there are a few
    /// frames more: with the next result it counts.
    fn nearly(&mut self) -> Option<(u8, u8)> {
        let frames = self.symbols[self.parity].len();
        let code = self
            .verdicts
            .iter()
            .find(|v| v.certain + 1 == LOOKS && v.frames < OFTEN && frames >= v.frames + MORE && self.codes.contains(&v.code))?
            .code;
        self.settle(self.codes[0]);
        Some(code)
    }

    /// Takes what was found of the code looked at, once it is.
    fn looked(&mut self) {
        let Some(l) = self.looking.take_if(|l| waits() || l.thread.is_finished()) else { return };
        let certain = l.thread.join().ok().flatten().is_some_and(|f| f.certain());
        self.verdicts.retain(|v| v.code == l.code || self.seen < v.at + CERTAIN_FOR);
        let i = self.verdicts.iter().position(|v| v.code == l.code).unwrap_or_else(|| {
            self.verdicts.push(Verdict { code: l.code, certain: 0, since: 0, frames: 0, at: 0 });
            self.verdicts.len() - 1
        });
        let v = &mut self.verdicts[i];
        if self.seen >= v.since + CERTAIN_FOR {
            v.certain = 0;
        }
        if certain {
            v.certain += 1;
            v.since = l.at;
        }
        (v.frames, v.at) = (l.frames, l.at);
    }

    /// The frames so far on the comb of a code. None with too few.
    fn case(&self, code: (u8, u8)) -> Option<Case> {
        let symbols: Vec<&Symbol> = self.symbols[self.parity].iter().filter(|s| s.delay.is_some()).collect();
        if symbols.len() < ENOUGH {
            return None;
        }
        let comb = comb_carriers(code.1);
        // (the noise: most carriers have no code)
        let mut power = vec![0.0f32; CARRIERS];
        for s in &symbols {
            power.iter_mut().zip(&s.carriers).for_each(|(p, c)| *p += c.norm_sqr());
        }
        let noise = *power.select_nth_unstable_by(CARRIERS / 2, |a, b| a.total_cmp(b)).1 / symbols.len() as f32;
        let frames = symbols
            .iter()
            .map(|s| {
                let d = s.delay.unwrap_or(0);
                std::array::from_fn(|n| s.carriers[comb[n].0] * self.weights[comb[n].0] * self.tables.turn(comb[n].1 * d))
            })
            .collect();
        let lacks = comb.iter().map(|c| noise * self.lacks[c.0]).collect();
        Some(Case { main: code.0, comb, frames, noise, lacks, tables: self.tables.clone() })
    }

    /// The frames with codes put to one delay by the strongest one.
    fn settle(&mut self, strongest: (u8, u8)) {
        let parity = self.parity;
        self.symbols[parity ^ 1].clear();
        let lit = groups(strongest.0);
        let comb: Vec<_> = comb_carriers(strongest.1).into_iter().filter(|c| lit[c.2]).collect();
        let mut buf = vec![Complex32::new(0.0, 0.0); STEPS];
        for n in 0..self.symbols[parity].len() {
            if self.symbols[parity][n].delay.is_some() {
                continue;
            }
            // by the frames before it, as the transmitter's echoes make them; the
            // first one by the phases of the reference symbol
            let before = self.together(parity, n, &comb);
            let place = self.symbols[parity][n].place;
            let last =
                n.checked_sub(1).map(|n| &self.symbols[parity][n]).and_then(|s| Some((s.delay? as f64 - 2.0 * (place - s.place)) as f32));
            let (mut best, mut near) = ((0.0f32, 0), (0.0f32, 0));
            let scale = before.as_ref().map_or(comb.len() as f32, |b| b.iter().map(|b| b.norm_sqr()).sum());
            for own in [false, true] {
                buf.fill(Complex32::new(0.0, 0.0));
                for (j, &(i, k, _)) in comb.iter().enumerate() {
                    let by = match &before {
                        Some(b) => b[j].conj(),
                        None if own => self.tables.prs[i],
                        None => self.tables.prs[i & !1],
                    };
                    buf[k.rem_euclid(STEPS as i32) as usize] = self.symbols[parity][n].carriers[i] * self.weights[i] * by;
                }
                self.tables.fft.process(&mut buf);
                for d in -2 * DELAYS..=2 * DELAYS {
                    let e = buf[d.rem_euclid(STEPS as i32) as usize].norm_sqr();
                    if e > best.0 {
                        best = (e, d);
                    }
                    if e > near.0 && last.is_some_and(|l| (d as f32 - l).abs() <= NEAR) {
                        near = (e, d);
                    }
                }
                if before.is_some() {
                    break;
                }
            }
            if best.0 < TOLD * scale {
                best.1 = last.map_or(0, |l| l.round() as i32);
            } else if near.0 >= ALIKE * best.0 {
                best = near;
            }
            self.symbols[parity][n].delay = Some(best.1);
        }
    }

    /// The carriers `comb` of the last frames before the `n`th, put together.
    fn together(&self, parity: usize, n: usize, comb: &[(usize, i32, usize)]) -> Option<Vec<Complex32>> {
        let mut sum: Option<Vec<Complex32>> = None;
        for s in self.symbols[parity].range(n.saturating_sub(BEFORE)..n) {
            let d = s.delay?;
            let y: Vec<Complex32> = comb.iter().map(|&(i, k, _)| s.carriers[i] * self.weights[i] * self.tables.turn(k * d)).collect();
            match &mut sum {
                None => sum = Some(y),
                Some(sum) => {
                    let c = dot(&y, sum);
                    let phase = c / c.norm().max(1e-30);
                    sum.iter_mut().zip(&y).for_each(|(s, y)| *s += y * phase);
                }
            }
        }
        sum
    }
}

/// The pairs of a code's carriers (the first of each).
fn code_pairs(main: u8, sub: u8) -> Vec<usize> {
    let lit = groups(main);
    comb_carriers(sub).into_iter().take(32).filter(|c| lit[c.2]).map(|c| c.0).collect()
}

/// The power of a code (`pairs`: the first carriers of its pairs) in some frames: all
/// of it over the noise in the parts, or what the two of each pair have in common in
/// every frame, where a transmitter's phase turns against the strongest one's.
fn level_of(tables: &Tables, parts: &[Part], pairs: &[usize], noise: f32) -> f32 {
    let all: f32 = parts.iter().map(|p| pairs.iter().map(|&i| p.sum[i].norm_sqr() + p.sum[i + 1].norm_sqr()).sum::<f32>()).sum();
    let in_common = [0, 1].map(|own| {
        let of = |y: &[Complex32]| pairs.iter().map(|&i| (y[i] * tables.prs[i]).conj() * y[i + 1] * tables.prs[i + own]).sum::<Complex32>();
        parts.iter().map(|p| p.symbols.iter().map(|y| of(y)).sum::<Complex32>() * p.symbols.len() as f32).sum::<Complex32>().norm()
    });
    let count = pairs.len() as f32;
    in_common.map(|c| c / count).into_iter().fold(all / (2.0 * count) - noise, f32::max)
}

/// What the stronger ones of some codes make on the carriers of each.
fn made(tables: &Tables, parts: &[Part], codes: &[(u8, u8, f32)]) -> Made {
    let frames = parts.iter().map(|p| p.symbols.len()).sum();
    let power = |y: &[Complex32], pairs: &[usize]| pairs.iter().map(|&i| (y[i] * y[i + 1]).norm()).sum::<f32>() / pairs.len().max(1) as f32;
    let first = code_pairs(codes[0].0, codes[0].1);
    let strongest: f32 = parts.iter().map(|p| power(&p.sum, &first)).sum::<f32>().max(1e-30);
    // the codes, and what is as strong on the combs without one (two transmitters
    // there may give none): the pairs and the power of each
    let noise: f32 = parts.iter().map(|p| median(&p.sum) / std::f32::consts::LN_2).sum::<f32>() / strongest;
    let mut all: Vec<(Option<(u8, u8)>, Vec<usize>, f32)> = Vec::new();
    for &(main, sub, level) in codes {
        // (the result is of more frames than these, before the gain changed perhaps:
        // the level is the one here where it stands clear, and a code that is not here
        // as it should be has gone)
        let pairs = code_pairs(main, sub);
        let here = level_of(tables, parts, &pairs, noise * strongest) / strongest;
        if here > CLEAR_HERE * noise {
            all.push((Some((main, sub)), pairs, here));
        } else if level < here + CLEAR_HERE * noise {
            all.push((Some((main, sub)), pairs, level));
        }
    }
    if all.is_empty() {
        return Made { result: 0, frames, codes: Vec::new(), offset: None };
    }
    for sub in (0..24u8).filter(|s| codes.iter().all(|c| c.1 != *s)) {
        let groups: Vec<(Vec<usize>, f32)> = (0..8)
            .map(|g| {
                let pairs: Vec<usize> = (0..4).map(|b| 384 * b + 48 * g + 2 * sub as usize).collect();
                let level = parts.iter().map(|p| power(&p.sum, &pairs)).sum::<f32>() / strongest;
                (pairs, level)
            })
            .collect();
        let most = groups.iter().map(|g| g.1).fold(0.0, f32::max);
        if most > NO_CODE.max(4.0 * noise) {
            let lit: Vec<&(Vec<usize>, f32)> = groups.iter().filter(|g| g.1 > 0.1 * most).collect();
            let level = lit.iter().map(|g| g.1).sum::<f32>() / lit.len() as f32;
            all.push((None, lit.iter().flat_map(|g| g.0.iter().copied()).collect(), level));
        }
    }
    all.sort_by(|a, b| b.2.total_cmp(&a.2));
    // the power on each carrier that those taken so far explain (fitted anew with
    // each of them), in all parts together, and how many it was left out of
    // (a look for each half at least: a part alone is looked at twice)
    let mut fits: Vec<Option<Bent>> = vec![None; parts.len().max(2)];
    let mut explained = |taken: &[usize]| {
        let mut lit: Vec<usize> = taken.iter().flat_map(|&t| all[t].1.iter().flat_map(|&i| [i, i + 1])).collect();
        lit.sort_unstable();
        lit.dedup();
        let mut by = [vec![0.0f32; CARRIERS], vec![0.0f32; CARRIERS]];
        let mut offset = Some((0.0, 0.0));
        let count = fits.len() as f32;
        let each = parts.len() as f32 / count;
        for (n, (part, fit)) in parts.iter().cycle().zip(&mut fits).enumerate() {
            let bend = &tables.bend;
            let f = fit.insert(bend.fit(&part.sum, &lit, fit.as_ref(), n % 2));
            let times = ((count as usize + 1 - n % 2) / 2) as f32;
            let one = each * (part.symbols.len() * part.symbols.len()) as f32;
            let (all, besides) = bend.explains_each(f, &part.symbols);
            for (by, besides) in by.iter_mut().zip(besides) {
                for (i, by) in by.iter_mut().enumerate() {
                    *by += one * (besides[i] + if left_out(i, n % 2) { all[i] * count / times } else { 0.0 });
                }
            }
            offset = offset.and_then(|a: (f32, f32)| {
                let (o, v) = bend.offset(&part.sum, f, n % 2)?;
                Some((a.0 + o / count, a.1 + v / (count * count)))
            });
        }
        (lit, by, offset)
    };
    let mut taken = vec![0];
    let mut found: Vec<Beside> = all.iter().map(|a| Beside { code: a.0.unwrap_or_default(), made: 0.0, sent: 1.0 }).collect();
    let mut offset = None;
    for _ in 0..ROUNDS {
        let (lit, by, off) = explained(&taken);
        offset = off;
        for n in (0..all.len()).filter(|n| !taken.contains(n)) {
            // (on the carriers they send themselves nobody knows)
            let own: Vec<usize> = all[n].1.iter().copied().filter(|i| lit.binary_search(i).is_err()).collect();
            let made = by.each_ref().map(|by| own.iter().map(|&i| 0.5 * (by[i] + by[i + 1])).sum::<f32>());
            let level = strongest * all[n].2;
            found[n].made = (made[0].max(made[1]) / own.len().max(1) as f32 / level).clamp(0.0, 1.0);
            found[n].sent =
                if all[n].0.is_some() { parts.iter().map(|p| tables.follows(&p.sum, &all[n].1)).sum::<f32>() / level } else { 0.0 }
                    .clamp(0.0, 1.0);
        }
        // the next ones, as many as cannot be made of each other
        let mut next: Vec<usize> =
            (0..all.len()).filter(|&n| !taken.contains(&n) && all[n].2 >= TAKES_PART && found[n].is_sent()).collect();
        let Some(&first) = next.first() else { break };
        next.retain(|&n| all[n].2 >= TOGETHER * all[first].2);
        next.truncate(TAKEN.saturating_sub(taken.len()));
        if next.is_empty() {
            break;
        }
        taken.extend(next);
    }
    let codes = found.into_iter().zip(&all).filter(|(_, a)| a.0.is_some()).map(|(f, _)| f).collect();
    Made { result: 0, frames, codes, offset }
}

/// A code and the frames so far on its comb.
struct Case {
    main: u8,
    comb: Vec<(usize, i32, usize)>,
    /// The carriers of the comb, the delay of each frame taken out.
    frames: Vec<[Complex32; 64]>,
    /// The noise power of a carrier, and how much of it each one lacks (`TiiMix::weigh`).
    noise: f32,
    lacks: Vec<f32>,
    tables: Arc<Tables>,
}

impl Case {
    /// What explains the energy on the comb. None with nothing over the noise.
    fn fit(&self) -> Option<Fit> {
        let (main, frames) = (self.main, &self.frames[..]);
        let whole = self.look()?;
        let power = whole.total / 32.0 / whole.noise.max(1e-30);
        // the channel of a distant transmitter changes within seconds: a strong
        // code is looked at in moments, each by itself, a weak one in all frames
        let length = ((MOMENT / power).ceil() as usize).clamp(MOMENT_MIN, frames.len());
        let count = (frames.len() / length).clamp(1, MOMENTS);
        let moments: Vec<Vec<Complex32>> = if count == 1 {
            vec![whole.r.clone()]
        } else {
            (0..count).map(|n| self.correlation(&frames[n * frames.len() / count..][..length], whole.own)).collect()
        };
        // (over all moments together: the delays stay, the phases do not)
        let energy = moments.iter().map(|r| (0..64).map(|i| r[65 * i].re).sum::<f32>()).sum::<f32>();
        let noise = whole.noise * moments.len() as f32;
        let total = energy - 64.0 * noise;
        if total <= 0.0 {
            return None;
        }
        let share = |energy: f32, dims: f32| (energy - dims * noise) / total;
        let looked_at = (length * moments.len()).min(frames.len()) as f32;
        let mut fit = Fit {
            inside: whole.inside(main, frames.len()),
            outside: whole.outside(main, frames.len()),
            with: 0.0,
            without: 0.0,
            unsure: UNSURE * noise / total / looked_at.sqrt(),
            power,
            frames: frames.len(),
        };
        if fit.certain() {
            return Some(fit);
        }
        fit.with = whole.rays(main, 1).first().map_or(0.0, |a| share(whole.closer(&moments, &[*a]), 2.0));
        let (with, without) = whole.pairs(main);
        for (best, pairs) in [(&mut fit.with, with), (&mut fit.without, without)] {
            for (_, a, b) in pairs {
                *best = best.max(share(whole.closer(&moments, &[a, b]), 4.0));
            }
        }
        Some(fit)
    }

    /// The comb over all frames. None with nothing over the noise.
    fn look(&self) -> Option<Comb<'_>> {
        let with = |own: bool| Comb::new(self, self.correlation(&self.frames, own), own);
        // (which phase the second carriers have)
        let top = |c: &Comb| c.energy.iter().flatten().fold(0.0f32, |a, &b| a.max(b));
        let (a, b) = (with(false), with(true));
        let c = if top(&a) >= top(&b) { a } else { b };
        (c.total > 0.0).then_some(c)
    }

    /// How the carriers go together over some frames, the phases of the reference
    /// symbol taken out.
    fn correlation(&self, frames: &[[Complex32; 64]], own: bool) -> Vec<Complex32> {
        let zero = Complex32::new(0.0, 0.0);
        let prs: Vec<Complex32> = self.comb.iter().map(|&(i, ..)| self.tables.prs[if own { i } else { i & !1 }]).collect();
        let mut r = vec![zero; 64 * 64];
        let mut y = [zero; 64];
        for f in frames {
            y.iter_mut().zip(f).zip(&prs).for_each(|((y, c), p)| *y = c * p);
            for (row, c) in r.chunks_exact_mut(64).zip(&y) {
                row.iter_mut().zip(&y).for_each(|(r, b)| *r += c * b.conj());
            }
        }
        r.iter_mut().for_each(|c| *c /= frames.len() as f32);
        self.lacks.iter().enumerate().for_each(|(i, l)| r[65 * i].re += l);
        r
    }
}

/// Delays looked at (`DELAYS` to each side, in steps).
const LOOKED: usize = 4 * DELAYS as usize + 1;

/// A main identifier at a delay (steps).
#[derive(Clone, Copy)]
struct Ray {
    main: u8,
    delay: i32,
    energy: f32,
}

/// The comb of a code: how its 64 carriers go together, and the energy of each
/// main identifier at each delay.
struct Comb<'a> {
    tables: &'a Tables,
    /// The second carriers have a phase of their own.
    own: bool,
    /// The energy over the noise, and the noise of a carrier.
    total: f32,
    noise: f32,
    /// Correlation of the carriers (64 x 64).
    r: Vec<Complex32>,
    /// Their numbers and groups.
    carriers: Vec<(i32, usize)>,
    energy: Vec<Vec<f32>>,
    /// What two delays have in common over the carriers of each group, by the
    /// difference (steps, `2 * LOOKED - 1` of them).
    alike: Vec<Vec<Complex32>>,
}

/// Two rays and what they explain.
type Pair = (f32, Ray, Ray);

/// The best pairs of rays so far, one for each two main identifiers.
#[derive(Default)]
struct Best {
    pairs: Vec<Pair>,
}

impl Best {
    /// What a pair has to explain to be among them.
    fn least(&self) -> f32 {
        if self.pairs.len() < CLOSER {
            0.0
        } else {
            self.pairs[CLOSER - 1].0
        }
    }

    fn add(&mut self, p: Pair) {
        let ids = |a: &Ray, b: &Ray| (a.main.min(b.main), a.main.max(b.main));
        match self.pairs.iter_mut().find(|q| ids(&q.1, &q.2) == ids(&p.1, &p.2)) {
            Some(q) if q.0 >= p.0 => return,
            Some(q) => *q = p,
            None => self.pairs.push(p),
        }
        self.pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
        self.pairs.truncate(CLOSER);
    }
}

impl<'a> Comb<'a> {
    fn new(case: &'a Case, r: Vec<Complex32>, own: bool) -> Self {
        let (comb, tables, noise) = (&case.comb, &*case.tables, case.noise);
        let total = (0..64).map(|i| r[65 * i].re).sum::<f32>() - 64.0 * noise;
        let carriers: Vec<(i32, usize)> = comb.iter().map(|&(_, k, g)| (k, g)).collect();
        let zero = Complex32::new(0.0, 0.0);
        // the energy at a delay: the carriers of two groups at a time, by the
        // distance of the carriers (real for both orders together, so two such
        // sums go through one transform)
        let of = |g: usize| (0..64).filter(move |&i| comb[i].2 == g);
        let pairs: Vec<(usize, usize)> = (0..8).flat_map(|g| (g..8).map(move |h| (g, h))).collect();
        let mut parts: Vec<Vec<f32>> = Vec::with_capacity(pairs.len());
        let mut buf = vec![zero; STEPS];
        for two in pairs.chunks(2) {
            buf.fill(zero);
            for (&(g, h), by) in two.iter().zip([Complex32::new(1.0, 0.0), Complex32::new(0.0, 1.0)]) {
                for a in of(g) {
                    for b in of(h) {
                        let d = carriers[a].0 - carriers[b].0;
                        let c = r[64 * a + b] / 32.0;
                        buf[d.rem_euclid(STEPS as i32) as usize] += c * by;
                        if g != h {
                            buf[(-d).rem_euclid(STEPS as i32) as usize] += c.conj() * by;
                        }
                    }
                }
            }
            tables.fft.process(&mut buf);
            let at = |i: usize| buf[(i as i32 - 2 * DELAYS).rem_euclid(STEPS as i32) as usize];
            parts.push((0..LOOKED).map(|i| at(i).re).collect());
            parts.push((0..LOOKED).map(|i| at(i).im).collect());
        }
        let energy = (0..70)
            .map(|m| {
                let lit = groups(m);
                let mut e = vec![0.0f32; LOOKED];
                for ((g, h), part) in pairs.iter().zip(&parts) {
                    if lit[*g] && lit[*h] {
                        e.iter_mut().zip(part).for_each(|(e, p)| *e += p);
                    }
                }
                e
            })
            .collect();
        let alike = (0..8)
            .map(|g| {
                buf.fill(zero);
                of(g).for_each(|i| buf[carriers[i].0.rem_euclid(STEPS as i32) as usize] += 1.0 / 32.0);
                tables.fft.process(&mut buf);
                (0..2 * LOOKED - 1).map(|i| buf[(i as i32 + 1 - LOOKED as i32).rem_euclid(STEPS as i32) as usize]).collect()
            })
            .collect();
        Comb { tables, own, total, noise, r, carriers, energy, alike }
    }

    /// The part of the comb that is signals in the groups of a main identifier
    /// only.
    fn inside(&self, main: u8, frames: usize) -> f32 {
        // (the signals: what goes together over the frames more than noise does)
        let (energy, signals) = eigen(self.r.clone(), 64);
        let most = OVER * self.noise * (1.0 + (64.0 / frames as f32).sqrt()).powi(2);
        let n = energy.iter().take(SIGNALS).filter(|&&e| e > most).count();
        // (the sums of them with the least outside: a channel that changes makes
        // more than one signal of a transmitter)
        let lit = groups(main);
        let outside: Vec<usize> = (0..64).filter(|&i| !lit[self.carriers[i].1]).collect();
        let m = (0..n * n).map(|i| outside.iter().map(|&c| signals[i / n][c].conj() * signals[i % n][c]).sum()).collect();
        let (leaks, sums) = eigen(m, n);
        let mut inside = 0.0;
        for (leak, sum) in leaks.iter().zip(&sums).rev() {
            let level = 1.0 / sum.iter().zip(&energy).map(|(s, e)| s.norm_sqr() / (e - self.noise)).sum::<f32>();
            let noise = 32.0 * self.noise / (frames as f32 * level) * (1.0 + self.noise / level);
            if noise < HIDES && *leak <= INSIDE * noise + LEAKS {
                inside += level;
            }
        }
        inside / self.total
    }

    /// The power of the strongest group outside of a main identifier, with twice
    /// its noise, over that of the weakest inside.
    fn outside(&self, main: u8, frames: usize) -> f32 {
        let mut power = [-self.noise; 8];
        for (i, c) in self.carriers.iter().enumerate() {
            power[c.1] += self.r[65 * i].re / 8.0;
        }
        let lit = groups(main);
        let of = |inside: bool| (0..8).filter(move |&g| lit[g] == inside).map(|g| power[g]);
        let most = of(false).fold(0.0f32, f32::max) + 2.0 * self.noise / (8.0 * frames as f32).sqrt();
        let least = of(true).fold(f32::MAX, f32::min);
        if least > 0.0 {
            most / least
        } else {
            f32::MAX
        }
    }

    /// The best delays of a main identifier.
    fn rays(&self, main: u8, peaks: usize) -> Vec<Ray> {
        let e = &self.energy[main as usize];
        let mut top: Vec<usize> = (1..LOOKED - 1).filter(|&i| e[i] >= e[i - 1] && e[i] > e[i + 1]).collect();
        top.sort_by(|&a, &b| e[b].total_cmp(&e[a]));
        let mut rays: Vec<Ray> = Vec::with_capacity(peaks);
        for i in top {
            let delay = i as i32 - 2 * DELAYS;
            if rays.iter().all(|r| (r.delay - delay).abs() >= APART) {
                rays.push(Ray { main, delay, energy: e[i] });
                if rays.len() == peaks {
                    break;
                }
            }
        }
        rays
    }

    /// The two rays that explain most, one of them of `main`, and two others: the
    /// best few of each.
    fn pairs(&self, main: u8) -> (Vec<Pair>, Vec<Pair>) {
        let mut first: Vec<Ray> = (0..70).filter(|&m| m != main).flat_map(|m| self.rays(m, PEAKS)).collect();
        first.sort_by(|a, b| b.energy.total_cmp(&a.energy));
        first.truncate(FIRST);
        first.extend(self.rays(main, PEAKS));
        let peak: Vec<f32> = self.energy.iter().map(|e| e.iter().fold(0.0f32, |a, &b| a.max(b))).collect();
        // (the best few pairs of each kind, then those closer)
        let (mut with, mut without) = (Best::default(), Best::default());
        for p in first {
            let across = self.across(&p);
            for m in 0..70 {
                let best = if p.main == main || m == main { &mut with } else { &mut without };
                let shared = (tii_pattern(p.main) & tii_pattern(m)).count_ones() as f32 / 4.0;
                if m != p.main && (p.energy + peak[m as usize]) / (1.0 - shared) <= best.least() {
                    continue;
                }
                if let Some(b) = self.beside(&p, m, &across, best.least()) {
                    best.add(b);
                }
            }
        }
        (with.pairs, without.pairs)
    }

    /// The part of a ray in the energy of any other, by group and delay.
    fn across(&self, p: &Ray) -> Vec<Vec<Complex32>> {
        let w = times(&self.r, &self.vector(p.main, p.delay as f32));
        let mut buf = vec![Complex32::new(0.0, 0.0); STEPS];
        (0..8)
            .map(|g| {
                buf.fill(Complex32::new(0.0, 0.0));
                for (&(k, _), w) in self.carriers.iter().zip(&w).filter(|(c, _)| c.1 == g) {
                    buf[k.rem_euclid(STEPS as i32) as usize] = w / 32f32.sqrt();
                }
                self.tables.fft.process(&mut buf);
                (0..LOOKED as i32).map(|i| buf[(i - 2 * DELAYS).rem_euclid(STEPS as i32) as usize]).collect()
            })
            .collect()
    }

    /// The best delay of `main` beside the ray `p`, where they explain more than `least`.
    fn beside(&self, p: &Ray, main: u8, across: &[Vec<Complex32>], least: f32) -> Option<Pair> {
        let zero = Complex32::new(0.0, 0.0);
        let (la, lb) = (groups(p.main), groups(main));
        let mut x = vec![zero; LOOKED];
        let mut g = vec![zero; LOOKED];
        let from = (LOOKED as i32 - 1 - 2 * DELAYS - p.delay) as usize;
        for i in (0..8).filter(|&i| lb[i]) {
            x.iter_mut().zip(&across[i]).for_each(|(x, a)| *x += a);
            if la[i] {
                g.iter_mut().zip(&self.alike[i][from..]).for_each(|(g, a)| *g += a);
            }
        }
        let e = &self.energy[main as usize];
        let both: Vec<f32> = e
            .iter()
            .zip(&x)
            .zip(&g)
            .map(|((e, x), g)| (p.energy + e - 2.0 * (x.re * g.re + x.im * g.im)) / (1.0 - g.norm_sqr()).max(0.05))
            .collect();
        let mut best = (least, None);
        for (i, &v) in both.iter().enumerate() {
            if v > best.0 && (main != p.main || (i as i32 - 2 * DELAYS - p.delay).abs() >= APART) {
                best = (v, Some(i));
            }
        }
        best.1.map(|i| (best.0, *p, Ray { main, delay: i as i32 - 2 * DELAYS, energy: e[i] }))
    }

    /// The energy some rays explain in all moments together, each with an echo
    /// close to it, at the best delays near theirs.
    fn closer(&self, moments: &[Vec<Complex32>], rays: &[Ray]) -> f32 {
        let of = |at: &[f32]| {
            let v: Vec<_> = rays.iter().zip(at).flat_map(|(r, d)| [self.vector(r.main, d - ECHO), self.vector(r.main, d + ECHO)]).collect();
            let base = span(v);
            moments.iter().map(|r| base.iter().map(|u| dot(u, &times(r, u)).re).sum::<f32>()).sum::<f32>()
        };
        let mut at: Vec<f32> = rays.iter().map(|r| r.delay as f32).collect();
        let (mut best, mut by) = (of(&at), 1.0f32);
        while by > 0.2 {
            let mut moved = false;
            for i in 0..at.len() {
                for d in [by, -by] {
                    let mut to = at.clone();
                    to[i] += d;
                    let e = of(&to);
                    if e > best {
                        (best, at, moved) = (e, to, true);
                        break;
                    }
                }
            }
            if !moved {
                by /= 2.0;
            }
        }
        best
    }

    /// The carriers of a main identifier at a delay, of energy one.
    fn vector(&self, main: u8, delay: f32) -> Vec<Complex32> {
        let lit = groups(main);
        let by = -2.0 * std::f32::consts::PI * delay / STEPS as f32;
        self.carriers
            .iter()
            .map(|&(k, g)| if lit[g] { Complex32::from_polar(1.0 / 32f32.sqrt(), by * k as f32) } else { Complex32::new(0.0, 0.0) })
            .collect()
    }
}

/// The eigenvalues of a Hermitian matrix, the greatest first, and their vectors
/// (Jacobi's method).
fn eigen(mut a: Vec<Complex32>, n: usize) -> (Vec<f32>, Vec<Vec<Complex32>>) {
    let mut v: Vec<Vec<Complex32>> = (0..n).map(|i| (0..n).map(|j| Complex32::new((i == j) as u8 as f32, 0.0)).collect()).collect();
    let least = 1e-6 * (0..n).map(|i| a[i * n + i].re).sum::<f32>() / n.max(1) as f32;
    for _ in 0..12 {
        let mut turned = false;
        for p in 0..n {
            for q in p + 1..n {
                let (c, e) = (a[p * n + q], a[p * n + q].norm());
                if e <= least {
                    continue;
                }
                turned = true;
                let tau = (a[q * n + q].re - a[p * n + p].re) / (2.0 * e);
                let t = 1.0f32.copysign(tau) / (tau.abs() + (1.0 + tau * tau).sqrt());
                let cos = 1.0 / (1.0 + t * t).sqrt();
                let sin = c.conj() / e * t * cos;
                let turn = |x: Complex32, y: Complex32| (x * cos - y * sin, x * sin.conj() + y * cos);
                for i in 0..n {
                    (a[i * n + p], a[i * n + q]) = turn(a[i * n + p], a[i * n + q]);
                }
                for i in 0..n {
                    let (x, y) = turn(a[p * n + i].conj(), a[q * n + i].conj());
                    (a[p * n + i], a[q * n + i]) = (x.conj(), y.conj());
                }
                for i in 0..n {
                    (v[p][i], v[q][i]) = turn(v[p][i], v[q][i]);
                }
            }
        }
        if !turned {
            break;
        }
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&i, &j| a[j * n + j].re.total_cmp(&a[i * n + i].re));
    (order.iter().map(|&i| a[i * n + i].re).collect(), order.iter().map(|&i| std::mem::take(&mut v[i])).collect())
}

/// An orthonormal base of the span of some vectors.
fn span(v: Vec<Vec<Complex32>>) -> Vec<Vec<Complex32>> {
    let mut base: Vec<Vec<Complex32>> = Vec::with_capacity(v.len());
    for mut u in v {
        for b in &base {
            let c = dot(b, &u);
            u.iter_mut().zip(b).for_each(|(u, b)| *u -= b * c);
        }
        let n = dot(&u, &u).re;
        if n > 0.05 {
            u.iter_mut().for_each(|u| *u /= n.sqrt());
            base.push(u);
        }
    }
    base
}

fn times(r: &[Complex32], v: &[Complex32]) -> Vec<Complex32> {
    r.chunks_exact(64).map(|row| row.iter().zip(v).map(|(r, v)| r * v).sum()).collect()
}

fn dot(a: &[Complex32], b: &[Complex32]) -> Complex32 {
    a.iter().zip(b).map(|(a, b)| a.conj() * b).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A transmitter: its code, amplitude over the noise, delay (samples) and phase (turns).
    type Tx = (u8, u8, f32, f32, f32);

    /// Null symbols of some transmitters in noise of power one, each symbol a
    /// little early or late.
    fn symbols(tx: &[Tx], frames: usize, own: bool) -> Vec<Vec<Complex32>> {
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut uniform = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            ((seed >> 11) as f32 + 0.5) / (1u64 << 53) as f32
        };
        let tau = std::f32::consts::TAU;
        let tables = Tables::new();
        (0..frames)
            .map(|_| {
                let (late, phase) = (2.0 * uniform() - 1.0, uniform());
                let mut fft: Vec<Complex32> = (0..T_U).map(|_| Complex32::from_polar((-uniform().ln()).sqrt(), tau * uniform())).collect();
                for &(main, sub, level, delay, turn) in tx {
                    let lit = groups(main);
                    for (i, k, _) in comb_carriers(sub).into_iter().filter(|c| lit[c.2]) {
                        let by = phase + turn - k as f32 * (delay + late) / T_U as f32;
                        fft[k.rem_euclid(T_U as i32) as usize] +=
                            tables.prs[if own { i } else { i & !1 }].conj() * Complex32::from_polar(level, tau * by);
                    }
                }
                fft
            })
            .collect()
    }

    /// Which of `codes` stand after some frames of the transmitters.
    fn stand(tx: &[Tx], own: bool, codes: &[(u8, u8)]) -> Vec<bool> {
        let mut mix = TiiMix::new();
        let mut last = Vec::new();
        for (n, s) in symbols(tx, 40, own).iter().enumerate() {
            mix.push(0, s, 1.0, 0.0);
            mix.work();
            if n % 8 == 7 {
                last = mix.judge(0, codes);
            }
        }
        last
    }

    /// 4 and 13 share group 4 of their comb: with it cancelled the rest is the
    /// pattern of 11 (delays 16 samples apart are three turns from block to block).
    fn cancelled(level: f32) -> [Tx; 2] {
        let shared = (0..8).find(|&g| groups(4)[g] && groups(13)[g]).unwrap();
        [(4, 1, level, 0.0, 0.0), (13, 1, level, 16.0, 0.5 + shared as f32 * 48.0 * 16.0 / T_U as f32)]
    }

    #[test]
    fn two_transmitters_make_no_third() {
        let others = tii_pattern(4) | tii_pattern(13);
        assert!(tii_pattern(4) & tii_pattern(13) != 0 && tii_pattern(11) & !others == 0, "the test has nothing to find");
        for own in [false, true] {
            for level in [1.5, 20.0] {
                assert!(!stand(&cancelled(level), own, &[(4, 1), (13, 1), (11, 1)])[2], "{own} {level}");
            }
        }
    }

    #[test]
    fn a_transmitter_is_certain() {
        // alone, weak, with a second path, with one or two others on its comb
        assert_eq!(stand(&[(11, 1, 5.0, 0.0, 0.0)], false, &[(11, 1)]), [true]);
        assert_eq!(stand(&[(50, 9, 20.0, 0.0, 0.0), (11, 1, 0.5, 60.0, 0.3)], false, &[(50, 9), (11, 1)]), [true, true]);
        assert_eq!(stand(&[(11, 1, 5.0, 0.0, 0.0), (11, 1, 4.0, 21.0, 0.4)], false, &[(11, 1)]), [true]);
        assert_eq!(stand(&[(11, 1, 5.0, 0.0, 0.0), (4, 1, 4.0, 90.0, 0.2)], false, &[(11, 1), (4, 1)]), [true, true]);
    }

    #[test]
    fn eigenvectors() {
        // a = sum of e v v^H with orthogonal vectors
        let u: Vec<Vec<Complex32>> = (0..3)
            .map(|j| (0..3).map(|i| Complex32::from_polar(1.0 / 3f32.sqrt(), std::f32::consts::TAU * (i * j) as f32 / 3.0)).collect())
            .collect();
        let e = [5.0, 2.0, 0.5];
        let a: Vec<Complex32> = (0..9).map(|k| (0..3).map(|j| u[j][k / 3] * u[j][k % 3].conj() * e[j]).sum()).collect();
        let (found, v) = eigen(a, 3);
        for j in 0..3 {
            assert!((found[j] - e[j]).abs() < 1e-4 && dot(&u[j], &v[j]).norm() > 0.9999, "{found:?} {v:?}");
        }
    }

    /// Echoes do not hide a transmitter whose groups alone have something; two
    /// others on the comb are not one.
    #[test]
    fn a_signal_in_the_groups_of_a_code_is_its_transmitter() {
        let echoes: Vec<Tx> =
            [(0.0, 0.0), (17.0, 0.3), (33.0, 0.7), (61.0, 0.1), (90.0, 0.5)].iter().map(|&(d, t)| (11, 1, 2.0, d, t)).collect();
        let look = |tx: &[Tx], code: (u8, u8)| {
            let mut mix = TiiMix::new();
            symbols(tx, 40, false).iter().for_each(|s| mix.push(0, s, 1.0, 0.0));
            mix.judge(0, &[(tx[0].0, tx[0].1), code]);
            mix.case(code).and_then(|c| c.fit()).unwrap()
        };
        let fit = look(&echoes, (11, 1));
        assert!(fit.inside > 0.9 && fit.outside < DARK && fit.certain(), "{fit:?}");
        for level in [1.5, 5.0, 20.0] {
            let fit = look(&cancelled(level), (11, 1));
            assert!(fit.inside == 0.0 && fit.outside > 0.5 && fit.without > 0.9 && !fit.certain(), "{level} {fit:?}");
        }
    }

    /// The code has to explain the comb, and much better than anything without it.
    #[test]
    fn a_somewhat_better_fit_is_not_certain() {
        let fit = |with, without, unsure| Fit { inside: 0.0, outside: 1.0, with, without, unsure, power: 1.0, frames: 64 };
        assert!(fit(0.97, 0.90, 0.01).certain() && fit(0.80, 0.55, 0.01).certain());
        // (hardly better, better but most is left, within the noise, little explained)
        for f in [fit(0.97, 0.95, 0.01), fit(0.78, 0.69, 0.003), fit(0.97, 0.90, 0.04), fit(0.55, 0.10, 0.01)] {
            assert!(!f.certain(), "{f:?}");
        }
        // (the parts over the whole: as they would be of it)
        assert!(fit(1.30, 1.00, 0.08).certain() && !fit(1.78, 1.65, 0.076).certain() && !fit(1.52, 1.40, 0.07).certain());
        // (less will do where the other groups are dim, but not nothing)
        let dim = |with, without| Fit { outside: 0.25, ..fit(with, without, 0.002) };
        assert!(dim(0.60, 0.51).certain() && dim(0.78, 0.69).certain());
        for f in [dim(0.83, 0.82), dim(0.60, 0.56), dim(0.45, 0.20), Fit { outside: 0.35, ..dim(0.60, 0.51) }] {
            assert!(!f.certain(), "{f:?}");
        }
    }

    /// Far echoes and a weaker transmitter on the comb: no two delays explain it.
    #[test]
    fn a_transmitter_with_far_echoes_is_certain() {
        // (another main identifier with one group more)
        let other = (0..70).find(|&m| (tii_pattern(m) & !tii_pattern(12)).count_ones() == 1).unwrap();
        let mut tx: Vec<Tx> = [(0.65, 0.0, 0.0), (0.37, 99.0, 0.3), (0.32, -88.0, 0.7), (0.26, -196.0, 0.1), (0.2, 55.0, 0.5)]
            .iter()
            .map(|&(a, d, t)| (12, 6, 5.0 * a, d, t))
            .collect();
        tx.push((other, 6, 2.0, 40.0, 0.2));
        let mut mix = TiiMix::new();
        symbols(&tx, 40, false).iter().for_each(|s| mix.push(0, s, 1.0, 0.0));
        mix.judge(0, &[(12, 6)]);
        let fit = mix.case((12, 6)).and_then(|c| c.fit()).unwrap();
        assert!(fit.inside < MOST && fit.outside > DARK && fit.outside < DIM && fit.with < 0.8 && fit.certain(), "{fit:?}");
        assert_eq!(stand(&tx, false, &[(12, 6)]), [true]);
    }

    /// A pattern with every other group only has two delays that explain it alike:
    /// the frames stay on one of them, also when the window moves.
    #[test]
    fn the_delays_stay_together() {
        for (main, level) in [(49, 1.0), (49, 5.0), (20, 1.0), (11, 1.0), (49, 0.3)] {
            let mut mix = TiiMix::new();
            let mut s = symbols(&[(main, 9, level, 0.0, 0.0), (main, 9, 0.8 * level, 7.0, 0.3)], 64, false);
            for (n, s) in s.iter_mut().enumerate() {
                let place = [0, 16, 16, -5, 21][n % 5];
                for k in -768..=768i32 {
                    s[k.rem_euclid(T_U as i32) as usize] *=
                        Complex32::from_polar(1.0, std::f32::consts::TAU * (k * place) as f32 / T_U as f32);
                }
                mix.push(0, s, 1.0, place as f64);
            }
            mix.judge(0, &[(main, 9)]);
            let at: Vec<f32> = mix.symbols[0].iter().filter_map(|s| Some(s.delay? as f32 + 2.0 * s.place as f32)).collect();
            let far = at.windows(2).filter(|w| (w[1] - w[0]).abs() > NEAR).count();
            assert_eq!((at.len(), far), (64, 0), "{main} {level}: {at:?}");
        }
    }

    /// A code waits until two looks were certain of it, and another signal starts
    /// anew.
    #[test]
    fn a_code_waits_for_its_turn() {
        let mut mix = TiiMix::new();
        let s = symbols(&[(11, 1, 5.0, 0.0, 0.0)], 32, false);
        let next = |mix: &mut TiiMix, s: &[Vec<Complex32>]| {
            s.iter().for_each(|s| mix.push(0, s, 1.0, 0.0));
            let told = mix.judge(0, &[(11, 1)]);
            mix.work();
            told
        };
        assert_eq!(next(&mut mix, &s[..8]), [false]);
        assert_eq!(next(&mut mix, &s[8..9]), [false]);
        assert_eq!(next(&mut mix, &s[9..16]), [true]);
        // (the second look between two results, with a few frames more)
        mix.restart();
        assert_eq!(next(&mut mix, &s[..8]), [false]);
        for s in &s[8..15] {
            mix.push(0, s, 1.0, 0.0);
            mix.work();
        }
        assert_eq!(next(&mut mix, &s[15..16]), [true]);
        // (frames of another gain do not go with these; what was found stays)
        mix.clear();
        assert_eq!(next(&mut mix, &s[16..24]), [true]);
        mix.restart();
        assert_eq!(next(&mut mix, &s[24..]), [false]);
    }

    /// What was found of a code counts for some minutes only.
    #[test]
    fn a_code_not_certain_for_long_is_no_longer_told() {
        let mut mix = TiiMix::new();
        symbols(&[(11, 1, 5.0, 0.0, 0.0)], 8, false).iter().for_each(|s| mix.push(0, s, 1.0, 0.0));
        let at = mix.seen;
        mix.verdicts.push(Verdict { code: (11, 1), certain: LOOKS, since: at, frames: 8, at });
        mix.seen = at + CERTAIN_FOR - 1;
        assert_eq!(mix.judge(0, &[(11, 1)]), [true]);
        mix.seen = at + CERTAIN_FOR;
        assert_eq!(mix.judge(0, &[(11, 1)]), [false]);
    }
}
