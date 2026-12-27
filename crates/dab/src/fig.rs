//! FIG parsing (EN 300 401 clause 5.2 / 6 / 8) into the [`Ensemble`] database.

use crate::charset;
use crate::ensemble::*;
use crate::puncture::{eep_bitrate, eep_code_rate, uep_info, Protection};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
struct ExtLabel {
    toggle: Option<bool>,
    count: u8,
    ucs2: bool,
    segments: HashMap<u8, Vec<u8>>,
}

impl ExtLabel {
    fn assemble(&self) -> Option<String> {
        if self.count == 0 || (0..self.count).any(|i| !self.segments.contains_key(&i)) {
            return None;
        }
        let mut bytes = Vec::new();
        for i in 0..self.count {
            bytes.extend_from_slice(&self.segments[&i]);
        }
        Some(charset::decode(&bytes, if self.ucs2 { 6 } else { 15 }))
    }
}

/// Pending information that refers to components by (SId, SCIdS) before FIG 0/8 arrived.
type CompKey = (u32, u8);

/// A service or sub-channel counts as no longer signalled when its FIG 0/2 or
/// FIG 0/1 entry was missing for this many of its mean repetition intervals...
const AGE_INTERVALS: f32 = 20.0;
/// ...and at least this many good FIBs (about 10 s of error-free FIC)...
const MIN_AGE: u64 = 1250;
/// ...or this many while the interval is based on few sightings.
const AGE_UNKNOWN: u64 = 3 * MIN_AGE;

/// Linking (FIG 0/6), frequency information (FIG 0/21) and services in other
/// ensembles (FIG 0/24) no longer repeated for this many good FIBs (15 minutes
/// of error-free FIC) are gone. The slowest multiplexes send the whole of it
/// every 2 minutes (rate E, the default of ODR-DabMux: 119.8 s measured),
/// others every few seconds.
const LINKING_AGE: u64 = 15 * 60 * 125;

/// The parts of the linking information, each with the time it was last seen.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Linked {
    /// A FIG 0/6 set (LSN, OE, hard, international) and one id of it (kind, ECC, id).
    Set(u16, bool, bool, bool),
    Id(u16, bool, bool, bool, u8, Option<u8>, u32),
    /// A FIG 0/21 entry (region, OE, id, R&M) and one frequency of it (kHz).
    Fi(u16, bool, u32, u8),
    Freq(u16, bool, u32, u8, u32),
    /// A FIG 0/24 service and one other ensemble of it.
    Oe(u32),
    OeEid(u32, u16),
}

/// Sightings of the FIG 0/1 or 0/2 entry of a sub-channel or service, counted in
/// good FIBs. That clock only advances with received FIC data, and the mean
/// interval between sightings measured with it does not depend on the FIB error
/// rate, so weak reception does not make entries disappear.
#[derive(Clone, Copy, Debug)]
struct Seen {
    at: u64,
    count: u32,
    interval: f32,
}

impl Seen {
    fn new(at: u64) -> Self {
        Seen { at, count: 0, interval: 0.0 }
    }

    fn saw(&mut self, at: u64) {
        if at == self.at && self.count > 0 {
            return;
        }
        if self.count > 0 {
            // running mean, later averaged over about 20 sightings
            let w = (1.0 / self.count as f32).max(0.05);
            self.interval += ((at - self.at) as f32 - self.interval) * w;
        }
        self.count += 1;
        self.at = at;
    }

    fn expired(&self, now: u64) -> bool {
        let min = if self.count > 8 { MIN_AGE } else { AGE_UNKNOWN };
        now.saturating_sub(self.at) > ((self.interval * AGE_INTERVALS) as u64).max(min)
    }
}

/// Services of a multiplex kept at most (a real one has a few dozen): a
/// hostile stream cannot fill the memory with made-up ones.
const MAX_SERVICES: usize = 256;

#[derive(Default)]
pub struct FigParser {
    pub ensemble: Ensemble,
    /// Incremented whenever the database changes.
    pub revision: u64,
    ext_labels: HashMap<(u8, u32, u8), ExtLabel>,
    pending_ua: HashMap<CompKey, Vec<UserApp>>,
    pending_labels: HashMap<CompKey, Label>,
    /// Long labels from FIG 2 (keyed like `ext_labels`).
    long_labels: HashMap<(u8, u32, u8), String>,
    pub fig_count: u64,
    /// New or changed sub-channels / new services seen once: structural changes
    /// are taken over only when received twice, so a corrupted FIB that passes
    /// the CRC (likely with weak signals) cannot create phantom entries.
    pending_subch: HashMap<u8, Subchannel>,
    pending_svc: HashMap<u32, Vec<u8>>,
    /// Good FIBs parsed: the clock for ageing out entries no longer signalled.
    fibs: u64,
    svc_seen: HashMap<u32, Seen>,
    subch_seen: HashMap<u8, Seen>,
    /// Services aged out: FIG 1 labels alone do not bring them back.
    gone: HashSet<u32>,
    /// Another EId seen once (taken over when seen again).
    pending_eid: Option<u16>,
    /// The EIds of the last FIG 0/0 and the countries (LTO, ECC, table) of
    /// the last FIG 0/9: a first EId and any other country are taken when
    /// they came twice of them. A corrupted FIB passing its CRC (one in 65536,
    /// more with FIBs added up on a weak multiplex) brings a made-up one, and
    /// a scan that leaves the channel soon after keeps it: another multiplex
    /// or country on the map. Not "twice in a row": two multiplexes on the
    /// channel take turns.
    recent_eids: std::collections::VecDeque<(u16, bool)>,
    recent_ecc: std::collections::VecDeque<(i8, u8, u8)>,
    /// FIG 0/0 with the EId held in FIBs received as they are (`recovered`
    /// false): `Ensemble::eid_sure`.
    eid_direct: u32,
    /// The EIds of FIG 0/0 in received FIBs (not recovered) of about the last
    /// `COCHANNEL_FIBS`, by FIB: two multiplexes on the channel (`cochannel`).
    eid_log: std::collections::VecDeque<(u64, u16)>,
    /// Two (or more) multiplexes on the channel, their EIds: each keeps
    /// coming in FIG 0/0, the one after the other, again and again (a second
    /// multiplex of a network timed like the first, both too strong to let
    /// either be decoded).
    pub cochannel: Vec<u16>,
    /// `fibs` when the two were last seen in the window: `cochannel` stays
    /// `COCHANNEL_HOLD_FIBS` after.
    cochannel_at: u64,
    /// A label (FIG 1: extension, identifier, SCIdS) received once and not
    /// the one held: taken over when received again. A corrupted FIB that
    /// passes its CRC (one bad FIB in 65536, every few minutes on a weak
    /// signal) brings random letters with a few of the name left in place of
    /// a label, never the same twice.
    pending_label: HashMap<(u8, u32, u8), Label>,
    /// When the switching of an announcement (FIG 0/19, by cluster) was last
    /// seen: one no longer signalled ends even without the closing asw 0.
    ann_seen: HashMap<u8, u64>,
    /// Services with a static programme type (FIG 0/17), and when the dynamic
    /// one of each was last seen.
    pty_static: HashSet<u32>,
    pty_now_seen: HashMap<u32, u64>,
    /// When each part of the linking information was last seen.
    linked_seen: HashMap<Linked, u64>,
    /// The FIB being parsed was recovered from earlier receptions (fic.rs): its
    /// CIF count and announcement may be old ones. Set by the receiver.
    pub recovered: bool,
    /// The CIF count (0..4999) of the last FIG 0/0 of a received FIB, for the
    /// receiver to place an announced switch in its own frames (taken by it).
    pub cif_count: Option<u16>,
    /// A reconfiguration announced by FIG 0/0 (change flags and occurrence
    /// change), taken when the same announcement came twice.
    pub announced: Option<Announcement>,
    pending_announce: Option<Announcement>,
    /// The one switched to (`apply_next`): not taken again while FIG 0/0 still
    /// carries it.
    applied: Option<Announcement>,
    /// The next configuration (FIG 0/1 and 0/2 with the C/N flag) entry by entry
    /// (a multiplex groups the entries into FIGs as they fit its FIBs, each time
    /// otherwise), with how often each came the same: its sub-channels...
    next_subch: HashMap<u8, (Subchannel, u8)>,
    /// ...and its services, by (SId, P/D): the entry of FIG 0/2.
    next_svc: HashMap<(u32, bool), (Vec<u8>, u8)>,
}

/// FIBs (about 10 s: 12 a frame of 96 ms) in which two EIds are looked for.
const COCHANNEL_FIBS: u64 = 1250;

/// `recent_eids`, `recent_ecc`: how many are kept.
const RECENT: usize = 4;

/// `value` added to the last ones: whether it came twice of them.
fn twice_of_last<T: PartialEq>(recent: &mut std::collections::VecDeque<T>, value: T) -> bool {
    if recent.len() == RECENT {
        recent.pop_front();
    }
    recent.push_back(value);
    let last = recent.back().expect("just added");
    recent.iter().filter(|v| *v == last).count() >= 2
}
/// Each EId at least this often in them, and the one following the other at
/// least this often: two multiplexes on the channel.
const COCHANNEL_EACH: u32 = 3;
const COCHANNEL_CHANGES: u32 = 4;
/// FIBs (about 30 s, longer with FIBs lost) the two stay told after they were
/// last seen: one of them through for a while is no sign the other went (a
/// listener saw the warning come and go within seconds).
const COCHANNEL_HOLD_FIBS: u64 = 3750;

/// A multiplex reconfiguration announced in FIG 0/0 (EN 300 401 clause 6.5.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Announcement {
    /// 1: the sub-channels change, 2: the services, 3: both.
    pub flags: u8,
    /// The lower part (0..249) of the CIF count from which the next configuration applies.
    pub occurrence: u8,
}

fn u16be(d: &[u8], i: usize) -> u16 {
    ((d[i] as u16) << 8) | d[i + 1] as u16
}

fn u32be(d: &[u8], i: usize) -> u32 {
    ((d[i] as u32) << 24) | ((d[i + 1] as u32) << 16) | ((d[i + 2] as u32) << 8) | d[i + 3] as u32
}

impl FigParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn changed(&mut self) {
        self.revision += 1;
    }

    /// Whether a received label is to be taken: it is the one held now
    /// (`known`), or it came the same the last time.
    fn label_heard(&mut self, key: (u8, u32, u8), l: &Label, known: bool) -> bool {
        if known || self.pending_label.get(&key) == Some(l) {
            self.pending_label.remove(&key);
            return true;
        }
        // (made-up identifiers of corrupted FIBs must not fill the memory)
        if self.pending_label.len() >= 1024 {
            self.pending_label.clear();
        }
        self.pending_label.insert(key, l.clone());
        false
    }

    /// Long (FIG 2) label of the ensemble, a service or a component.
    pub fn long_label(&self, kind: u8, id: u32, scids: u8) -> Option<&String> {
        self.long_labels.get(&(kind, id, scids))
    }

    /// Remove the services and sub-channels whose FIG 0/2 / FIG 0/1 entries are
    /// no longer transmitted (e.g. a service taken off the multiplex).
    fn expire(&mut self) {
        let now = self.fibs;
        // a dynamic programme type no longer signalled: the item is over
        let stale: Vec<u32> = self.pty_now_seen.iter().filter(|(_, &at)| now.saturating_sub(at) > AGE_UNKNOWN).map(|(&s, _)| s).collect();
        for sid in stale {
            self.pty_now_seen.remove(&sid);
            if let Some(s) = self.ensemble.services.get_mut(&sid) {
                if s.pty_now.take().is_some() {
                    self.revision += 1;
                }
            }
        }
        // an announcement no longer switched (its FIG 0/19 repeats every second or so)
        let stale: Vec<u8> = self.ann_seen.iter().filter(|(_, &at)| now.saturating_sub(at) > MIN_AGE).map(|(&c, _)| c).collect();
        for c in stale {
            self.ann_seen.remove(&c);
            if self.ensemble.announcements.remove(&c).is_some() {
                self.revision += 1;
            }
        }
        let seen = &self.svc_seen;
        let gone: Vec<u32> = self.ensemble.services.keys().copied().filter(|sid| seen.get(sid).is_some_and(|s| s.expired(now))).collect();
        for sid in gone {
            self.ensemble.services.remove(&sid);
            self.ext_labels.retain(|&(kind, id, _), _| kind == 0 || id != sid);
            self.long_labels.retain(|&(kind, id, _), _| kind == 0 || id != sid);
            self.pending_labels.retain(|&(id, _), _| id != sid);
            self.pending_label.retain(|&(kind, id, _), _| kind == 0 || id != sid);
            self.pending_ua.retain(|&(id, _), _| id != sid);
            // a stream that makes up new services all the time must not fill the memory
            if self.gone.len() >= 4096 {
                self.gone.clear();
            }
            self.gone.insert(sid);
            self.changed();
        }
        let seen = &self.subch_seen;
        let stale: Vec<u8> = self.ensemble.subchannels.keys().copied().filter(|id| seen.get(id).is_some_and(|s| s.expired(now))).collect();
        for id in stale {
            self.ensemble.subchannels.remove(&id);
            self.changed();
        }
        // forget the sightings of entries that never got confirmed
        let services = &self.ensemble.services;
        self.svc_seen.retain(|sid, s| services.contains_key(sid) || !s.expired(now));
        let subchannels = &self.ensemble.subchannels;
        self.subch_seen.retain(|id, s| subchannels.contains_key(id) || !s.expired(now));
        self.expire_linking();
    }

    /// Drop the linking information no longer repeated (`LINKING_AGE`).
    fn expire_linking(&mut self) {
        let now = self.fibs;
        let seen = &self.linked_seen;
        let old = |k: Linked| seen.get(&k).is_some_and(|&at| now.saturating_sub(at) > LINKING_AGE);
        let e = &mut self.ensemble;
        let size = |e: &Ensemble| {
            (
                e.linkage.iter().map(|l| 1 + l.ids.len()).sum::<usize>(),
                e.frequency_info.iter().map(|f| 1 + f.frequencies.len()).sum::<usize>(),
                e.oe_services.iter().map(|o| 1 + o.eids.len()).sum::<usize>(),
            )
        };
        let before = size(e);
        e.linkage.retain_mut(|l| {
            let (lsn, oe, hard, ils) = (l.lsn, l.oe, l.hard, l.international);
            l.ids.retain(|i| !old(Linked::Id(lsn, oe, hard, ils, i.kind, i.ecc, i.id)));
            !old(Linked::Set(lsn, oe, hard, ils))
        });
        e.frequency_info.retain_mut(|f| {
            let (region, oe, id, rm) = (f.region_id, f.oe, f.id, f.rm);
            f.frequencies.retain(|x| !old(Linked::Freq(region, oe, id, rm, x.khz)));
            !old(Linked::Fi(region, oe, id, rm))
        });
        e.oe_services.retain_mut(|o| {
            let sid = o.sid;
            o.eids.retain(|&eid| !old(Linked::OeEid(sid, eid)));
            !old(Linked::Oe(sid))
        });
        if size(e) != before {
            self.changed();
        }
        self.linked_seen.retain(|_, at| now.saturating_sub(*at) <= LINKING_AGE);
    }

    /// Parse one FIB (30 bytes of FIG data).
    pub fn parse_fib(&mut self, fib: &[u8]) {
        self.fibs += 1;
        if self.fibs % 64 == 0 {
            self.expire();
        }
        let mut i = 0;
        while i < fib.len() {
            let hdr = fib[i];
            if hdr == 0xFF {
                break;
            }
            let ftype = hdr >> 5;
            let len = (hdr & 0x1F) as usize;
            if i + 1 + len > fib.len() || len == 0 {
                break;
            }
            let data = &fib[i + 1..i + 1 + len];
            self.fig_count += 1;
            match ftype {
                0 => self.fig0(data),
                1 => self.fig1(data),
                2 => self.fig2(data),
                _ => {}
            }
            i += 1 + len;
        }
    }

    fn fig0(&mut self, d: &[u8]) {
        if d.is_empty() {
            return;
        }
        let cn = d[0] & 0x80 != 0;
        let oe = d[0] & 0x40 != 0;
        let pd = d[0] & 0x20 != 0;
        let ext = d[0] & 0x1F;
        let body = &d[1..];
        // Only handle "current" configuration for structural FIGs.
        match ext {
            0 => self.fig0_0(body),
            1 if !cn => self.fig0_1(body),
            2 if !cn && !oe => self.fig0_2(body, pd),
            // the next configuration, sent before an announced reconfiguration
            1 => self.next_fig(1, false, body),
            2 if !oe => self.next_fig(2, pd, body),
            3 if !cn => self.fig0_3(body),
            5 => self.fig0_5(body),
            6 => self.fig0_6(body, cn, oe, pd),
            8 if !cn && !oe => self.fig0_8(body, pd),
            9 => self.fig0_9(body, pd),
            10 => self.fig0_10(body),
            13 if !cn && !oe => self.fig0_13(body, pd),
            14 if !cn => self.fig0_14(body),
            17 => self.fig0_17(body),
            18 if !oe => self.fig0_18(body),
            19 if !oe => self.fig0_19(body),
            21 => self.fig0_21(body, cn, oe),
            24 => self.fig0_24(body, cn, oe, pd),
            _ => {}
        }
    }

    fn fig0_0(&mut self, d: &[u8]) {
        if d.len() < 4 {
            return;
        }
        let eid = u16be(d, 0);
        if !self.recovered {
            self.note_eid(eid);
        }
        let direct = !self.recovered;
        if self.recent_eids.len() == RECENT {
            self.recent_eids.pop_front();
        }
        self.recent_eids.push_back((eid, direct));
        let again = self.recent_eids.iter().filter(|(e, _)| *e == eid).count() >= 2;
        let change = d[2] >> 6;
        let alarm = d[2] & 0x20 != 0;
        if self.ensemble.eid.is_none() && !again {
            return;
        }
        if self.ensemble.eid.is_some_and(|e| e != eid) {
            // another ensemble (e.g. a multiplex given a new identity): its
            // services, sub-channels and labels are not the old ones
            if self.pending_eid != Some(eid) {
                self.pending_eid = Some(eid);
                return;
            }
            let (fibs, fig_count, revision) = (self.fibs, self.fig_count, self.revision);
            let (eid_log, cochannel, cochannel_at) =
                (std::mem::take(&mut self.eid_log), std::mem::take(&mut self.cochannel), self.cochannel_at);
            let recent_eids = std::mem::take(&mut self.recent_eids);
            *self = Self::default();
            self.recent_eids = recent_eids;
            self.fibs = fibs;
            self.fig_count = fig_count;
            self.revision = revision + 1;
            self.eid_log = eid_log;
            self.cochannel = cochannel;
            self.cochannel_at = cochannel_at;
        }
        self.pending_eid = None;
        if !self.recovered {
            self.cif_count = Some((d[2] & 0x1F) as u16 * 250 + d[3] as u16);
            self.announcement(if change != 0 && d.len() >= 5 { Some(Announcement { flags: change, occurrence: d[4] }) } else { None });
        }
        if self.ensemble.eid != Some(eid) {
            self.eid_direct = self.recent_eids.iter().filter(|&&(e, d)| e == eid && d).count() as u32;
        } else if direct {
            self.eid_direct = self.eid_direct.saturating_add(1);
        }
        let sure = self.eid_direct >= 2;
        let e = &mut self.ensemble;
        if e.eid != Some(eid) || e.change_flags != change || e.alarm != alarm || e.eid_sure != sure {
            e.eid = Some(eid);
            e.eid_sure = sure;
            e.change_flags = change;
            e.alarm = alarm;
            self.changed();
        }
        self.ecc_of_data();
    }

    /// The ECC while FIG 0/9 has not told it: the one inside the 32 bit SIds of
    /// the data services (ECC, country, reference) of the country the EId has.
    /// They come ten times a second; FIG 0/9 once a second or less, and a weak
    /// multiplex is often left before it came through twice.
    fn ecc_of_data(&mut self) {
        let e = &mut self.ensemble;
        let (None, Some(id)) = (e.ecc, e.country_id()) else { return };
        let mut eccs = e.services.values().filter(|s| s.is_data && (s.sid >> 20) as u8 & 0x0F == id).map(|s| (s.sid >> 24) as u8);
        let Some(ecc) = eccs.next().filter(|&ecc| crate::tables::country(ecc, id).is_some()) else { return };
        if eccs.all(|other| other == ecc) {
            e.ecc = Some(ecc);
            self.changed();
        }
    }

    /// One more EId of a received FIG 0/0: which ones kept coming lately.
    fn note_eid(&mut self, eid: u16) {
        let now = self.fibs;
        self.eid_log.push_back((now, eid));
        while self.eid_log.front().is_some_and(|&(t, _)| now - t > COCHANNEL_FIBS) {
            self.eid_log.pop_front();
        }
        let mut counts: Vec<(u16, u32)> = Vec::new();
        let mut changes = 0;
        let mut last = None;
        for &(_, e) in &self.eid_log {
            match counts.iter_mut().find(|c| c.0 == e) {
                Some(c) => c.1 += 1,
                None => counts.push((e, 1)),
            }
            changes += (last.is_some_and(|l| l != e)) as u32;
            last = Some(e);
        }
        // (a multiplex given a new EId changes once: not two of them)
        let mut both: Vec<u16> = counts.iter().filter(|c| c.1 >= COCHANNEL_EACH).map(|c| c.0).collect();
        if both.len() < 2 || changes < COCHANNEL_CHANGES {
            both.clear();
        }
        both.sort();
        if both.is_empty() {
            // (gone only after a while without them)
            if self.cochannel.is_empty() || now - self.cochannel_at <= COCHANNEL_HOLD_FIBS {
                return;
            }
        } else {
            self.cochannel_at = now;
        }
        if both != self.cochannel {
            self.cochannel = both;
            self.changed();
        }
    }

    fn fig0_1(&mut self, d: &[u8]) {
        for sc in self.subchannels_of(d) {
            self.subchannel_seen(sc);
        }
    }

    /// A sub-channel of FIG 0/1: taken when it came the same twice in a row.
    fn subchannel_seen(&mut self, sc: Subchannel) {
        let id = sc.id;
        let now = self.fibs;
        self.subch_seen.entry(id).or_insert(Seen::new(now)).saw(now);
        if self.ensemble.subchannels.get(&id) == Some(&sc) {
            self.pending_subch.remove(&id);
            return;
        }
        if self.pending_subch.get(&id) != Some(&sc) {
            self.pending_subch.insert(id, sc);
            return;
        }
        self.pending_subch.remove(&id);
        // sub-channels overlapping the confirmed one belong to an earlier configuration
        let (s0, s1) = (sc.start, sc.start + sc.size);
        self.ensemble.subchannels.retain(|&k, o| k == id || o.start + o.size <= s0 || o.start >= s1);
        self.ensemble.subchannels.insert(id, sc);
        self.changed();
    }

    /// The sub-channels of a FIG 0/1.
    fn subchannels_of(&self, d: &[u8]) -> Vec<Subchannel> {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 3 <= d.len() {
            let id = d[i] >> 2;
            let start = (((d[i] & 0x03) as u16) << 8) | d[i + 1] as u16;
            let long = d[i + 2] & 0x80 != 0;
            let (prot, size, bitrate, label, rate) = if !long {
                let index = d[i + 2] & 0x3F;
                i += 3;
                match uep_info(index) {
                    Some((size, bitrate, level)) => (Protection::Uep { index }, size, bitrate, format!("UEP {level}"), String::new()),
                    None => continue,
                }
            } else {
                if i + 4 > d.len() {
                    break;
                }
                let option = (d[i + 2] >> 4) & 0x07;
                let level = (d[i + 2] >> 2) & 0x03;
                let size = (((d[i + 2] & 0x03) as u16) << 8) | d[i + 3] as u16;
                i += 4;
                let Some(bitrate) = eep_bitrate(option, level, size) else { continue };
                let label = format!("EEP {}-{}", level + 1, if option == 0 { 'A' } else { 'B' });
                (Protection::Eep { option, level }, size, bitrate, label, eep_code_rate(option, level).to_string())
            };
            let fec = self.ensemble.subchannels.get(&id).map(|s| s.fec_scheme).unwrap_or(0);
            let sc = Subchannel { id, start, size, protection: prot, bitrate, protection_label: label, code_rate: rate, fec_scheme: fec };
            // a CIF has 864 capacity units
            if size == 0 || start as u32 + size as u32 > 864 {
                continue;
            }
            out.push(sc);
        }
        out
    }

    /// FIG 0/0: a reconfiguration announced (`Some`) or none (`None`).
    fn announcement(&mut self, a: Option<Announcement>) {
        let Some(a) = a else {
            self.pending_announce = None;
            self.applied = None;
            return;
        };
        if self.applied == Some(a) || self.announced == Some(a) {
            return;
        }
        if self.pending_announce == Some(a) {
            self.pending_announce = None;
            self.announced = Some(a);
        } else {
            self.pending_announce = Some(a);
        }
    }

    /// A FIG 0/1 or 0/2 of the next configuration (C/N flag set): its entries.
    fn next_fig(&mut self, ext: u8, pd: bool, d: &[u8]) {
        // (corrupted FIBs that pass the CRC must not fill the memory)
        if self.next_subch.len() + self.next_svc.len() >= 512 {
            self.next_subch.clear();
            self.next_svc.clear();
        }
        if ext == 1 {
            for sc in self.subchannels_of(d) {
                count_same(self.next_subch.entry(sc.id).or_insert((sc.clone(), 0)), sc);
            }
        } else {
            for (sid, entry) in fig0_2_entries(d, pd) {
                count_same(self.next_svc.entry((sid, pd)).or_insert((entry.clone(), 0)), entry);
            }
        }
    }

    /// The switch of an announced reconfiguration, at its CIF: the next
    /// configuration becomes the current one at once, without waiting for it to
    /// come twice as the current one (it came twice as the next one: a FIG of a
    /// corrupted FIB seen once is left out). What it no longer has goes as
    /// usual, when no longer signalled. Returns its sub-channels.
    pub fn apply_next(&mut self) -> Vec<Subchannel> {
        self.applied = self.announced.take().or(self.applied);
        self.pending_announce = None;
        let mut subchannels: Vec<Subchannel> = self.next_subch.drain().filter(|(_, (_, n))| *n >= 2).map(|(_, (sc, _))| sc).collect();
        subchannels.sort_by_key(|sc| sc.id);
        let mut services: Vec<((u32, bool), Vec<u8>)> =
            self.next_svc.drain().filter(|(_, (_, n))| *n >= 2).map(|(k, (e, _))| (k, e)).collect();
        services.sort_by_key(|s| s.0);
        // sub-channels first: the services refer to them (each given twice, the
        // way a new one is taken)
        for sc in &subchannels {
            self.subchannel_seen(sc.clone());
            self.subchannel_seen(sc.clone());
        }
        for ((_, pd), entry) in &services {
            self.fig0_2(entry, *pd);
            self.fig0_2(entry, *pd);
        }
        subchannels
    }

    fn fig0_2(&mut self, d: &[u8], pd: bool) {
        let mut i = 0;
        let sid_len = if pd { 4 } else { 2 };
        while i + sid_len < d.len() {
            let entry_start = i;
            let sid = if pd { u32be(d, i) } else { u16be(d, i) as u32 };
            i += sid_len;
            let ca_id = (d[i] >> 4) & 0x07;
            let ncomp = (d[i] & 0x0F) as usize;
            i += 1;
            if i + 2 * ncomp > d.len() {
                break;
            }
            let mut comps = Vec::with_capacity(ncomp);
            for _ in 0..ncomp {
                let tmid = d[i] >> 6;
                let primary = d[i + 1] & 0x02 != 0;
                let ca = d[i + 1] & 0x01 != 0;
                let (ctype, subch, scid) = match tmid {
                    0 | 1 => (d[i] & 0x3F, Some(d[i + 1] >> 2), None),
                    3 => (0, None, Some((((d[i] & 0x3F) as u16) << 6) | (d[i + 1] >> 2) as u16)),
                    _ => (d[i] & 0x3F, None, None),
                };
                comps.push((tmid, ctype, subch, scid, primary, ca));
                i += 2;
            }
            let now = self.fibs;
            self.svc_seen.entry(sid).or_insert(Seen::new(now)).saw(now);
            // a new service, or other components of a known one (a reconfiguration),
            // is taken over when seen twice: a corrupted FIB that passes the CRC
            // must not change the organisation of the multiplex
            let same_set = self.ensemble.services.get(&sid).map(|s| {
                s.components.len() == comps.len()
                    && comps
                        .iter()
                        // (and the same audio type: MP2 and DAB+ in the same sub-channel are another service to decode)
                        .all(|&(tmid, ctype, subch, scid, _, _)| {
                            s.components.iter().any(|c| same_component(c, tmid, ctype, subch, scid) && (tmid == 3 || c.ctype == ctype))
                        })
            });
            if same_set != Some(true) {
                let entry = d[entry_start..i].to_vec();
                if self.pending_svc.get(&sid) != Some(&entry) {
                    if self.pending_svc.len() > 256 {
                        self.pending_svc.clear();
                    }
                    self.pending_svc.insert(sid, entry);
                    continue;
                }
                self.pending_svc.remove(&sid);
                self.gone.remove(&sid);
            }
            if self.ensemble.services.len() >= MAX_SERVICES && !self.ensemble.services.contains_key(&sid) {
                continue;
            }
            let svc = self.ensemble.services.entry(sid).or_insert_with(|| Service { sid, is_data: pd, ..Default::default() });
            // the entry lists every component of the service: one that is not in it
            // any more went away (e.g. the service moved to another sub-channel)
            let before = svc.components.len();
            svc.components.retain(|c| comps.iter().any(|&(tmid, ctype, subch, scid, _, _)| same_component(c, tmid, ctype, subch, scid)));
            let mut changed = svc.ca_id != ca_id || svc.components.len() != before;
            svc.ca_id = ca_id;
            for (tmid, ctype, subch, scid, primary, ca) in comps {
                let existing = svc.components.iter_mut().find(|c| same_component(c, tmid, ctype, subch, scid));
                match existing {
                    Some(c) => {
                        if c.ctype != ctype && tmid != 3 || c.primary != primary || c.ca != ca {
                            if tmid != 3 {
                                c.ctype = ctype;
                            }
                            c.primary = primary;
                            c.ca = ca;
                            changed = true;
                        }
                    }
                    None => {
                        svc.components.push(Component {
                            tmid,
                            ctype,
                            subch_id: subch,
                            scid,
                            scids: if primary { Some(0) } else { None },
                            primary,
                            ca,
                            label: None,
                            language: None,
                            user_apps: Vec::new(),
                            packet_address: None,
                            dg_flag: false,
                        });
                        changed = true;
                    }
                }
            }
            // primary component first
            svc.components.sort_by_key(|c| !c.primary);
            if changed {
                self.changed();
            }
        }
        if pd {
            self.ecc_of_data();
        }
        self.apply_pending();
    }
}

/// An entry held with how often it came the same in a row: one more, or the new
/// one once.
fn count_same<T: PartialEq>(held: &mut (T, u8), new: T) {
    if held.0 == new {
        held.1 = held.1.saturating_add(1);
    } else {
        *held = (new, 1);
    }
}

/// The entries of a FIG 0/2, each with its SId: the service and its components.
fn fig0_2_entries(d: &[u8], pd: bool) -> Vec<(u32, Vec<u8>)> {
    let sid_len = if pd { 4 } else { 2 };
    let mut out = Vec::new();
    let mut i = 0;
    while i + sid_len < d.len() {
        let sid = if pd { u32be(d, i) } else { u16be(d, i) as u32 };
        let end = i + sid_len + 1 + 2 * (d[i + sid_len] & 0x0F) as usize;
        if end > d.len() {
            break;
        }
        out.push((sid, d[i..end].to_vec()));
        i = end;
    }
    out
}

/// The same service component in two FIG 0/2 entries: by sub-channel (stream
/// modes), by SCId (packet mode) or by FIDCId (TMId 2 of older multiplexes).
fn same_component(c: &Component, tmid: u8, ctype: u8, subch: Option<u8>, scid: Option<u16>) -> bool {
    c.tmid == tmid
        && match tmid {
            0 | 1 => c.subch_id == subch,
            3 => c.scid == scid,
            _ => c.ctype == ctype,
        }
}

impl FigParser {
    fn fig0_3(&mut self, d: &[u8]) {
        let mut i = 0;
        while i + 5 <= d.len() {
            let scid = (u16be(d, i) >> 4) & 0x0FFF;
            let caorg = d[i + 1] & 0x01 != 0;
            let dg_flag = d[i + 2] & 0x80 != 0;
            let dscty = d[i + 2] & 0x3F;
            let subch = d[i + 3] >> 2;
            let addr = u16be(d, i + 3) & 0x03FF;
            i += 5 + if caorg { 2 } else { 0 };
            let mut changed = false;
            for svc in self.ensemble.services.values_mut() {
                for c in svc.components.iter_mut().filter(|c| c.scid == Some(scid)) {
                    if c.subch_id != Some(subch) || c.packet_address != Some(addr) || c.ctype != dscty || c.dg_flag != !dg_flag {
                        c.subch_id = Some(subch);
                        c.packet_address = Some(addr);
                        c.ctype = dscty;
                        // DG flag 0 means data groups are used
                        c.dg_flag = !dg_flag;
                        changed = true;
                    }
                }
            }
            if changed {
                self.changed();
            }
        }
    }

    fn fig0_5(&mut self, d: &[u8]) {
        let mut i = 0;
        while i + 2 <= d.len() {
            let long = d[i] & 0x80 != 0;
            if !long {
                let fidc = d[i] & 0x40 != 0;
                let subch = d[i] & 0x3F;
                let lang = d[i + 1];
                i += 2;
                if fidc {
                    continue;
                }
                let mut changed = false;
                for svc in self.ensemble.services.values_mut() {
                    for c in svc.components.iter_mut().filter(|c| c.subch_id == Some(subch) && c.tmid != 3) {
                        if c.language != Some(lang) {
                            c.language = Some(lang);
                            changed = true;
                        }
                    }
                    if svc.primary().map(|c| c.subch_id == Some(subch) && c.tmid != 3).unwrap_or(false) {
                        svc.language = Some(lang);
                    }
                }
                if changed {
                    self.changed();
                }
            } else {
                if i + 3 > d.len() {
                    break;
                }
                let scid = u16be(d, i) & 0x0FFF;
                let lang = d[i + 2];
                i += 3;
                let mut changed = false;
                for svc in self.ensemble.services.values_mut() {
                    for c in svc.components.iter_mut().filter(|c| c.scid == Some(scid)) {
                        if c.language != Some(lang) {
                            c.language = Some(lang);
                            changed = true;
                        }
                    }
                }
                if changed {
                    self.changed();
                }
            }
        }
    }

    fn fig0_6(&mut self, d: &[u8], cn: bool, oe: bool, pd: bool) {
        let mut i = 0;
        while i + 2 <= d.len() {
            let id_list = d[i] & 0x80 != 0;
            let la = d[i] & 0x40 != 0;
            let sh = d[i] & 0x20 != 0;
            let ils = d[i] & 0x10 != 0;
            let lsn = u16be(d, i) & 0x0FFF;
            i += 2;
            let mut ids = Vec::new();
            let mut key_sid = None;
            if id_list {
                if i >= d.len() {
                    break;
                }
                let n = (d[i] & 0x0F) as usize;
                let idlq = (d[i] >> 5) & 0x03;
                i += 1;
                for j in 0..n {
                    let (ecc, id, step) = if pd {
                        if i + 4 > d.len() {
                            break;
                        }
                        (None, u32be(d, i), 4)
                    } else if ils {
                        if i + 3 > d.len() {
                            break;
                        }
                        (Some(d[i]), u16be(d, i + 1) as u32, 3)
                    } else {
                        if i + 2 > d.len() {
                            break;
                        }
                        (None, u16be(d, i) as u32, 2)
                    };
                    i += step;
                    if j == 0 && !oe && !cn {
                        key_sid = Some(id);
                        continue;
                    }
                    ids.push(LinkedId { kind: if pd { 0 } else { idlq }, ecc, id });
                }
            }
            let list = &mut self.ensemble.linkage;
            let pos = list.iter().position(|l| l.lsn == lsn && l.oe == oe && l.hard == sh && l.international == ils);
            if id_list || pos.is_some() {
                self.linked_seen.insert(Linked::Set(lsn, oe, sh, ils), self.fibs);
            }
            for id in &ids {
                self.linked_seen.insert(Linked::Id(lsn, oe, sh, ils, id.kind, id.ecc, id.id), self.fibs);
            }
            let mut changed = false;
            match pos {
                Some(p) => {
                    let l = &mut list[p];
                    if l.active != la {
                        l.active = la;
                        changed = true;
                    }
                    if key_sid.is_some() && l.key_sid != key_sid {
                        l.key_sid = key_sid;
                        changed = true;
                    }
                    for id in ids {
                        if !l.ids.contains(&id) {
                            l.ids.push(id);
                            changed = true;
                        }
                    }
                }
                None => {
                    if id_list {
                        list.push(LinkageSet { lsn, active: la, hard: sh, international: ils, oe, key_sid, ids });
                        changed = true;
                    }
                }
            }
            if changed {
                self.changed();
            }
        }
    }

    fn fig0_8(&mut self, d: &[u8], pd: bool) {
        let mut i = 0;
        let sid_len = if pd { 4 } else { 2 };
        while i + sid_len + 2 <= d.len() {
            let sid = if pd { u32be(d, i) } else { u16be(d, i) as u32 };
            i += sid_len;
            let ext = d[i] & 0x80 != 0;
            let scids = d[i] & 0x0F;
            i += 1;
            let long = d[i] & 0x80 != 0;
            let (subch, scid) = if long {
                if i + 2 > d.len() {
                    break;
                }
                let v = u16be(d, i) & 0x0FFF;
                i += 2;
                (None, Some(v))
            } else {
                let v = d[i] & 0x3F;
                i += 1;
                (Some(v), None)
            };
            if ext {
                i += 1;
            }
            let mut changed = false;
            if let Some(svc) = self.ensemble.services.get_mut(&sid) {
                for c in svc.components.iter_mut() {
                    let matches = match (subch, scid) {
                        (Some(s), _) => c.subch_id == Some(s) && c.tmid != 3,
                        (_, Some(id)) => c.scid == Some(id),
                        _ => false,
                    };
                    if matches && c.scids != Some(scids) {
                        c.scids = Some(scids);
                        changed = true;
                    }
                }
            }
            if changed {
                self.changed();
                self.apply_pending();
            }
        }
    }

    fn fig0_9(&mut self, d: &[u8], pd: bool) {
        if d.len() < 3 {
            return;
        }
        let ext = d[0] & 0x80 != 0;
        let mut lto = (d[0] & 0x3F) as i8;
        if lto & 0x20 != 0 {
            lto = -(lto & 0x1F);
        }
        let ecc = d[1];
        let table = d[2];
        let mut changed = false;
        let again = twice_of_last(&mut self.recent_ecc, (lto, ecc, table));
        let held = (self.ensemble.lto, self.ensemble.ecc, self.ensemble.inter_table_id);
        if held != (Some(lto), Some(ecc), Some(table)) {
            // (nor the services' ECCs of one not taken)
            if !again {
                return;
            }
            let e = &mut self.ensemble;
            e.lto = Some(lto);
            e.ecc = Some(ecc);
            e.inter_table_id = Some(table);
            changed = true;
        }
        let e = &mut self.ensemble;
        if ext {
            let mut i = 3;
            while i < d.len() {
                let n = (d[i] >> 6) as usize;
                i += 1;
                if pd {
                    // 32 bit SIds carry their own ECC
                    i += 4 * n;
                    continue;
                }
                if i >= d.len() {
                    break;
                }
                let secc = d[i];
                i += 1;
                for _ in 0..n {
                    if i + 2 > d.len() {
                        break;
                    }
                    let sid = u16be(d, i) as u32;
                    i += 2;
                    if let Some(s) = e.services.get_mut(&sid) {
                        if s.ecc != Some(secc) {
                            s.ecc = Some(secc);
                            changed = true;
                        }
                    }
                }
            }
        }
        if changed {
            self.changed();
        }
    }

    fn fig0_10(&mut self, d: &[u8]) {
        if d.len() < 4 {
            return;
        }
        let mjd = (((d[0] & 0x7F) as u32) << 10) | ((d[1] as u32) << 2) | (d[2] >> 6) as u32;
        let lsi = d[2] & 0x20 != 0;
        let utc_long = d[2] & 0x08 != 0;
        let hours = ((d[2] & 0x07) << 2) | (d[3] >> 6);
        let minutes = d[3] & 0x3F;
        let (seconds, millis) = if utc_long && d.len() >= 6 { (d[4] >> 2, (((d[4] & 0x03) as u16) << 8) | d[5] as u16) } else { (0, 0) };
        let t = DabTime { mjd, hours, minutes, seconds, millis, lsi };
        // time is not part of the revision counter (changes every minute)
        self.ensemble.time = Some(t);
    }

    fn fig0_13(&mut self, d: &[u8], pd: bool) {
        let mut i = 0;
        let sid_len = if pd { 4 } else { 2 };
        while i + sid_len < d.len() {
            let sid = if pd { u32be(d, i) } else { u16be(d, i) as u32 };
            i += sid_len;
            let scids = d[i] >> 4;
            let n = (d[i] & 0x0F) as usize;
            i += 1;
            let mut uas = Vec::new();
            for _ in 0..n {
                if i + 2 > d.len() {
                    break;
                }
                let ua_type = u16be(d, i) >> 5;
                let len = (d[i + 1] & 0x1F) as usize;
                i += 2;
                if i + len > d.len() {
                    break;
                }
                let data = d[i..i + len].to_vec();
                i += len;
                let (xpad, dscty, dg) = if !pd && len >= 2 {
                    let ca = data[0] & 0x80 != 0;
                    let _ = ca;
                    (Some(data[0] & 0x1F), Some(data[1] & 0x3F), data[1] & 0x80 == 0)
                } else {
                    (None, None, false)
                };
                uas.push(UserApp { ua_type, xpad_app_type: xpad, dscty, dg_flag: dg, data });
            }
            self.pending_ua.insert((sid, scids), uas);
        }
        self.apply_pending();
    }

    fn fig0_14(&mut self, d: &[u8]) {
        for &b in d {
            let id = b >> 2;
            let fec = b & 0x03;
            if let Some(s) = self.ensemble.subchannels.get_mut(&id) {
                if s.fec_scheme != fec {
                    s.fec_scheme = fec;
                    self.revision += 1;
                }
            }
        }
    }

    fn fig0_17(&mut self, d: &[u8]) {
        let mut i = 0;
        while i + 4 <= d.len() {
            let sid = u16be(d, i) as u32;
            let sd = d[i + 2] & 0x80 != 0;
            let l_flag = d[i + 2] & 0x20 != 0;
            let cc_flag = d[i + 2] & 0x10 != 0;
            i += 3;
            if l_flag {
                i += 1;
            }
            if i >= d.len() {
                break;
            }
            let pty = d[i] & 0x1F;
            i += 1;
            if cc_flag {
                i += 1;
            }
            let Some(s) = self.ensemble.services.get_mut(&sid) else { continue };
            // the static and the dynamic one apart: a service sending both would
            // otherwise flip between them ("Culture", "Jazz Music", "Culture"...)
            if sd {
                self.pty_now_seen.insert(sid, self.fibs);
                if s.pty_now != Some(pty) {
                    s.pty_now = Some(pty);
                    self.revision += 1;
                }
                if !self.pty_static.contains(&sid) && (s.pty != Some(pty) || !s.pty_dynamic) {
                    s.pty = Some(pty);
                    s.pty_dynamic = true;
                    self.revision += 1;
                }
            } else {
                self.pty_static.insert(sid);
                if s.pty != Some(pty) || s.pty_dynamic {
                    s.pty = Some(pty);
                    s.pty_dynamic = false;
                    self.revision += 1;
                }
            }
        }
    }

    fn fig0_18(&mut self, d: &[u8]) {
        let mut i = 0;
        while i + 5 <= d.len() {
            let sid = u16be(d, i) as u32;
            let asu = u16be(d, i + 2);
            let n = (d[i + 4] & 0x1F) as usize;
            i += 5;
            if i + n > d.len() {
                break;
            }
            let clusters = d[i..i + n].to_vec();
            i += n;
            if let Some(s) = self.ensemble.services.get_mut(&sid) {
                if s.asu != asu || s.clusters != clusters {
                    s.asu = asu;
                    s.clusters = clusters;
                    self.revision += 1;
                }
            }
        }
    }

    fn fig0_19(&mut self, d: &[u8]) {
        let mut i = 0;
        while i + 4 <= d.len() {
            let cluster = d[i];
            let asw = u16be(d, i + 1);
            let new_flag = d[i + 3] & 0x80 != 0;
            let region_flag = d[i + 3] & 0x40 != 0;
            let subch_id = d[i + 3] & 0x3F;
            i += 4;
            let region = if region_flag && i < d.len() {
                let r = d[i] & 0x3F;
                i += 1;
                Some(r)
            } else {
                None
            };
            let a = AnnouncementSwitch { cluster, asw, new_flag, subch_id, region };
            let anns = &mut self.ensemble.announcements;
            if asw == 0 {
                self.ann_seen.remove(&cluster);
                if anns.remove(&cluster).is_some() {
                    self.revision += 1;
                }
            } else {
                self.ann_seen.insert(cluster, self.fibs);
                if anns.get(&cluster) != Some(&a) {
                    anns.insert(cluster, a);
                    self.revision += 1;
                }
            }
        }
    }

    fn fig0_21(&mut self, d: &[u8], _cn: bool, oe: bool) {
        let mut i = 0;
        while i + 2 <= d.len() {
            let region_id = ((d[i] as u16) << 3) | (d[i + 1] >> 5) as u16;
            let len = (d[i + 1] & 0x1F) as usize;
            i += 2;
            let end = (i + len).min(d.len());
            while i + 3 <= end {
                let mut id = u16be(d, i) as u32;
                let rm = d[i + 2] >> 4;
                let continuity = d[i + 2] & 0x08 != 0;
                let flen = (d[i + 2] & 0x07) as usize;
                i += 3;
                let fend = (i + flen).min(end);
                let mut freqs = Vec::new();
                match rm {
                    0 | 1 => {
                        while i + 3 <= fend {
                            let ctrl = d[i] >> 3;
                            let f = ((((d[i] & 0x07) as u32) << 16) | ((d[i + 1] as u32) << 8) | d[i + 2] as u32) * 16;
                            i += 3;
                            if f != 0 {
                                freqs.push(FrequencyEntry { khz: f, adjacent: Some(ctrl & 0x01 == 0), mode: Some((ctrl >> 1) & 0x07) });
                            }
                        }
                    }
                    8 | 9 => {
                        while i < fend {
                            let code = d[i] as u32;
                            i += 1;
                            if code != 0 && code < 205 {
                                freqs.push(FrequencyEntry { khz: 87_500 + code * 100, adjacent: None, mode: None });
                            }
                        }
                    }
                    10 => {
                        while i < fend {
                            let code = d[i] as u32;
                            i += 1;
                            if code != 0 {
                                let khz = if code < 16 { 144 + code * 9 } else { 387 + code * 9 };
                                freqs.push(FrequencyEntry { khz, adjacent: None, mode: None });
                            }
                        }
                    }
                    12 => {
                        while i + 2 <= fend {
                            let khz = u16be(d, i) as u32 * 5;
                            i += 2;
                            if khz != 0 {
                                freqs.push(FrequencyEntry { khz, adjacent: None, mode: None });
                            }
                        }
                    }
                    6 | 14 => {
                        if i < fend {
                            id |= (d[i] as u32) << 16;
                            i += 1;
                        }
                        while i + 2 <= fend {
                            let v = u16be(d, i);
                            i += 2;
                            let khz = if rm == 6 && v & 0x8000 != 0 { (v & 0x7FFF) as u32 * 10 } else { (v & 0x7FFF) as u32 };
                            if khz != 0 {
                                freqs.push(FrequencyEntry { khz, adjacent: None, mode: None });
                            }
                        }
                    }
                    _ => {}
                }
                i = fend;
                self.linked_seen.insert(Linked::Fi(region_id, oe, id, rm), self.fibs);
                for f in &freqs {
                    self.linked_seen.insert(Linked::Freq(region_id, oe, id, rm, f.khz), self.fibs);
                }
                let list = &mut self.ensemble.frequency_info;
                let pos = list.iter().position(|f| f.id == id && f.rm == rm && f.oe == oe && f.region_id == region_id);
                let mut changed = false;
                match pos {
                    Some(p) => {
                        let fi = &mut list[p];
                        if fi.continuity != continuity {
                            fi.continuity = continuity;
                            changed = true;
                        }
                        for f in freqs {
                            if !fi.frequencies.iter().any(|x| x.khz == f.khz) {
                                fi.frequencies.push(f);
                                changed = true;
                            }
                        }
                        fi.frequencies.sort_by_key(|f| f.khz);
                    }
                    None => {
                        let mut freqs = freqs;
                        freqs.sort_by_key(|f| f.khz);
                        list.push(FrequencyInfo { region_id, oe, id, rm, continuity, frequencies: freqs });
                        changed = true;
                    }
                }
                if changed {
                    self.revision += 1;
                }
            }
            i = end;
        }
    }

    fn fig0_24(&mut self, d: &[u8], cn: bool, oe: bool, pd: bool) {
        let _ = (cn, oe);
        let mut i = 0;
        let sid_len = if pd { 4 } else { 2 };
        while i + sid_len < d.len() {
            let sid = if pd { u32be(d, i) } else { u16be(d, i) as u32 };
            i += sid_len;
            let ca_id = (d[i] >> 4) & 0x07;
            let n = (d[i] & 0x0F) as usize;
            i += 1;
            let mut eids = Vec::new();
            for _ in 0..n {
                if i + 2 > d.len() {
                    break;
                }
                eids.push(u16be(d, i));
                i += 2;
            }
            self.linked_seen.insert(Linked::Oe(sid), self.fibs);
            for &e in &eids {
                self.linked_seen.insert(Linked::OeEid(sid, e), self.fibs);
            }
            let list = &mut self.ensemble.oe_services;
            let mut changed = false;
            match list.iter_mut().find(|o| o.sid == sid) {
                Some(o) => {
                    for e in eids {
                        if !o.eids.contains(&e) {
                            o.eids.push(e);
                            changed = true;
                        }
                    }
                }
                None => {
                    list.push(OeService { sid, ca_id, eids });
                    changed = true;
                }
            }
            if changed {
                self.revision += 1;
            }
        }
    }

    fn fig1(&mut self, d: &[u8]) {
        if d.is_empty() {
            return;
        }
        let charset = d[0] >> 4;
        let oe = d[0] & 0x08 != 0;
        let ext = d[0] & 0x07;
        if oe {
            return;
        }
        let body = &d[1..];
        let label_at = |off: usize| -> Option<Label> {
            if body.len() < off + 18 {
                return None;
            }
            let text = charset::decode(&body[off..off + 16], charset);
            let flags = u16be(body, off + 16);
            Some(Label::new(text, flags))
        };
        match ext {
            0 => {
                // (it says whose name it is: of two multiplexes on the channel
                // the other one may come through for a moment)
                if body.len() < 2 || self.ensemble.eid != Some(u16be(body, 0)) {
                    return;
                }
                if let Some(l) = label_at(2) {
                    let known = self.ensemble.label.as_ref() == Some(&l);
                    if self.label_heard((0, 0, 0), &l, known) && !known {
                        self.ensemble.label = Some(l);
                        self.changed();
                    }
                }
            }
            1 => {
                if body.len() < 2 {
                    return;
                }
                let sid = u16be(body, 0) as u32;
                if let Some(l) = label_at(2) {
                    if self.gone.contains(&sid) {
                        return;
                    }
                    if self.ensemble.services.len() >= MAX_SERVICES && !self.ensemble.services.contains_key(&sid) {
                        return;
                    }
                    let known = self.ensemble.services.get(&sid).and_then(|s| s.label.as_ref()) == Some(&l);
                    if !self.label_heard((1, sid, 0), &l, known) {
                        return;
                    }
                    self.svc_seen.entry(sid).or_insert(Seen::new(self.fibs));
                    let svc = self.ensemble.services.entry(sid).or_insert_with(|| Service { sid, ..Default::default() });
                    if svc.label.as_ref() != Some(&l) {
                        svc.label = Some(l);
                        self.changed();
                    }
                }
            }
            4 => {
                if body.is_empty() {
                    return;
                }
                let pd = body[0] & 0x80 != 0;
                let scids = body[0] & 0x0F;
                let (sid, off) = if pd {
                    if body.len() < 5 {
                        return;
                    }
                    (u32be(body, 1), 5)
                } else {
                    if body.len() < 3 {
                        return;
                    }
                    (u16be(body, 1) as u32, 3)
                };
                if let Some(l) = label_at(off) {
                    let known = self.pending_labels.get(&(sid, scids)) == Some(&l);
                    if self.label_heard((4, sid, scids), &l, known) {
                        self.pending_labels.insert((sid, scids), l);
                        self.apply_pending();
                    }
                }
            }
            5 => {
                if body.len() < 4 {
                    return;
                }
                let sid = u32be(body, 0);
                if let Some(l) = label_at(4) {
                    if self.gone.contains(&sid) {
                        return;
                    }
                    if self.ensemble.services.len() >= MAX_SERVICES && !self.ensemble.services.contains_key(&sid) {
                        return;
                    }
                    let known = self.ensemble.services.get(&sid).and_then(|s| s.label.as_ref()) == Some(&l);
                    if !self.label_heard((5, sid, 0), &l, known) {
                        return;
                    }
                    self.svc_seen.entry(sid).or_insert(Seen::new(self.fibs));
                    let svc = self.ensemble.services.entry(sid).or_insert_with(|| Service { sid, is_data: true, ..Default::default() });
                    if svc.label.as_ref() != Some(&l) {
                        svc.label = Some(l);
                        self.changed();
                    }
                }
            }
            _ => {}
        }
    }

    fn fig2(&mut self, d: &[u8]) {
        if d.is_empty() {
            return;
        }
        let toggle = d[0] & 0x80 != 0;
        let seg = (d[0] >> 4) & 0x07;
        let rfu = d[0] & 0x08 != 0;
        let ext = d[0] & 0x07;
        let body = &d[1..];
        let (id, scids, idlen) = match ext {
            0 | 1 => {
                if body.len() < 2 {
                    return;
                }
                (u16be(body, 0) as u32, 0u8, 2)
            }
            4 => {
                if body.is_empty() {
                    return;
                }
                let pd = body[0] & 0x80 != 0;
                let scids = body[0] & 0x0F;
                if pd {
                    if body.len() < 5 {
                        return;
                    }
                    (u32be(body, 1), scids, 5)
                } else {
                    if body.len() < 3 {
                        return;
                    }
                    (u16be(body, 1) as u32, scids, 3)
                }
            }
            5 => {
                if body.len() < 4 {
                    return;
                }
                (u32be(body, 0), 0, 4)
            }
            _ => return,
        };
        let mut f = &body[idlen..];
        let key = (ext, id, scids);
        let entry = self.ext_labels.entry(key).or_default();
        if entry.toggle != Some(toggle) {
            entry.segments.clear();
            entry.count = 0;
            entry.toggle = Some(toggle);
        }
        if seg == 0 {
            if f.is_empty() {
                return;
            }
            entry.ucs2 = f[0] & 0x80 != 0;
            entry.count = ((f[0] >> 4) & 0x07) + 1;
            let skip = if rfu { 1 } else { 3 };
            if f.len() < skip {
                return;
            }
            f = &f[skip..];
        }
        entry.segments.insert(seg, f.to_vec());
        if let Some(text) = entry.assemble() {
            let text = text.trim().to_string();
            if self.long_labels.get(&key) != Some(&text) {
                self.long_labels.insert(key, text);
                self.revision += 1;
            }
        }
    }

    /// Attach user applications and component labels waiting for FIG 0/2 / 0/8.
    fn apply_pending(&mut self) {
        let mut changed = false;
        let ens = &mut self.ensemble;
        for (&(sid, scids), uas) in self.pending_ua.iter() {
            if let Some(svc) = ens.services.get_mut(&sid) {
                let pos = svc.components.iter().position(|c| c.scids == Some(scids)).or_else(|| {
                    if scids == 0 {
                        svc.components.iter().position(|c| c.primary)
                    } else {
                        None
                    }
                });
                if let Some(p) = pos {
                    let c = &mut svc.components[p];
                    let mut uas = uas.clone();
                    if !c.is_audio() {
                        // X-PAD fields only exist for applications in the PAD of an audio component
                        for ua in uas.iter_mut() {
                            ua.xpad_app_type = None;
                            ua.dscty = None;
                            ua.dg_flag = false;
                        }
                    }
                    if c.user_apps != uas {
                        c.user_apps = uas;
                        changed = true;
                    }
                }
            }
        }
        for (&(sid, scids), label) in self.pending_labels.iter() {
            if let Some(svc) = ens.services.get_mut(&sid) {
                let comp = match svc.components.iter_mut().position(|c| c.scids == Some(scids)) {
                    Some(p) => Some(&mut svc.components[p]),
                    None if scids == 0 => svc.components.iter_mut().find(|c| c.primary),
                    None => None,
                };
                if let Some(c) = comp {
                    if c.label.as_ref() != Some(label) {
                        c.label = Some(label.clone());
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.revision += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fib(figs: &[Vec<u8>]) -> Vec<u8> {
        let mut f = figs.concat();
        assert!(f.len() <= 30);
        f.resize(30, 0xFF);
        f
    }

    fn fig0_0() -> Vec<u8> {
        vec![0x05, 0x00, 0x4D, 0x62, 0x00, 0x00]
    }

    /// FIG 0/0 of the EId `eid`.
    fn fig0_0_of(eid: u16) -> Vec<u8> {
        vec![0x05, 0x00, (eid >> 8) as u8, eid as u8, 0x00, 0x00]
    }

    /// FIG 0/9: LTO +1 h, ECC `ecc`, table 1, with one service ECC (`secc`
    /// for SId 0x4D62).
    fn fig0_9_of(ecc: u8, secc: u8) -> Vec<u8> {
        vec![0x08, 0x09, 0x82, ecc, 0x01, 0x40, secc, 0x4D, 0x62]
    }

    /// A corrupted FIB passing its CRC brings a made-up ECC once: the country
    /// is taken only when the same came twice of the last FIG 0/9, the first
    /// one too.
    #[test]
    fn an_ecc_seen_once_is_not_taken() {
        let mut p = FigParser::new();
        p.parse_fib(&fib(&[fig0_0()]));
        p.parse_fib(&fib(&[fig0_9_of(0xE2, 0xE2)]));
        assert_eq!(p.ensemble.ecc, None);
        p.parse_fib(&fib(&[fig0_9_of(0xE2, 0xE2)]));
        assert_eq!(p.ensemble.ecc, Some(0xE2));
        assert_eq!(p.ensemble.lto, Some(2));
        // one bad FIB among good ones: nothing moves
        p.parse_fib(&fib(&[fig0_9_of(0xFA, 0x02)]));
        p.parse_fib(&fib(&[fig0_9_of(0xE2, 0xE2)]));
        p.parse_fib(&fib(&[fig0_9_of(0x02, 0xFA)]));
        assert_eq!(p.ensemble.ecc, Some(0xE2));
        // a real change comes again and again
        p.parse_fib(&fib(&[fig0_9_of(0xE0, 0xE0)]));
        p.parse_fib(&fib(&[fig0_9_of(0xE0, 0xE0)]));
        assert_eq!(p.ensemble.ecc, Some(0xE0));
    }

    /// FIG 0/2 of the data service `sid` (32 bits), one packet mode component.
    fn fig0_2_data(sid: u32) -> Vec<u8> {
        let s = sid.to_be_bytes();
        vec![0x08, 0x22, s[0], s[1], s[2], s[3], 0x01, 0xC0, 0x06]
    }

    /// A data service of the country of the EId tells the ECC before FIG 0/9
    /// came twice; FIG 0/9 has the last word.
    #[test]
    fn a_data_service_tells_the_ecc() {
        let after = |fibs: &[Vec<u8>]| {
            let mut p = FigParser::new();
            for f in fibs {
                p.parse_fib(&fib(std::slice::from_ref(f)));
            }
            (p.ensemble.ecc, p.ensemble.lto)
        };
        let (eid, data) = (fig0_0(), fig0_2_data(0xE240_0017));
        // (a service is taken when it came the same twice)
        assert_eq!(after(&[eid.clone(), eid.clone(), data.clone()]), (None, None));
        assert_eq!(after(&[eid.clone(), eid.clone(), data.clone(), data.clone()]), (Some(0xE2), None));
        // before the EId
        assert_eq!(after(&[data.clone(), data.clone(), eid.clone(), eid.clone()]), (Some(0xE2), None));
        // FIG 0/9 says another one, before or after
        let e0 = fig0_9_of(0xE0, 0xE0);
        assert_eq!(after(&[eid.clone(), eid.clone(), data.clone(), data.clone(), e0.clone(), e0.clone()]), (Some(0xE0), Some(2)));
        assert_eq!(after(&[eid.clone(), eid.clone(), e0.clone(), e0.clone(), data.clone(), data.clone()]), (Some(0xE0), Some(2)));
        // nothing from a service of another country, an ECC that has no such country, or two that differ
        for sid in [0xE230_0017, 0x0240_0017] {
            assert_eq!(after(&[eid.clone(), eid.clone(), fig0_2_data(sid), fig0_2_data(sid)]), (None, None));
        }
        let other = fig0_2_data(0xE140_0018);
        assert_eq!(after(&[data.clone(), data, other.clone(), other, eid.clone(), eid]), (None, None));
    }

    /// The first EId of a multiplex likewise: a made-up one at the start of a
    /// weak multiplex is not its identity; two multiplexes on the channel
    /// taking turns still give one.
    #[test]
    fn a_first_eid_seen_once_is_not_taken() {
        let mut p = FigParser::new();
        p.parse_fib(&fib(&[fig0_0_of(0x6F3D)]));
        assert_eq!(p.ensemble.eid, None);
        p.parse_fib(&fib(&[fig0_0_of(0x1A2D)]));
        assert_eq!(p.ensemble.eid, None);
        p.parse_fib(&fib(&[fig0_0_of(0x1A2D)]));
        assert_eq!(p.ensemble.eid, Some(0x1A2D));
        assert!(p.ensemble.eid_sure);
        let mut p = FigParser::new();
        for eid in [0x1A2B, 0x1A2C, 0x1A2B] {
            p.parse_fib(&fib(&[fig0_0_of(eid)]));
        }
        assert_eq!(p.ensemble.eid, Some(0x1A2B));
    }

    /// An EId from FIBs added up from earlier receptions is the multiplex's,
    /// but goes to the server map only once two FIBs received as they are
    /// brought it.
    #[test]
    fn an_eid_from_added_up_fibs_is_not_sure() {
        let mut p = FigParser::new();
        p.recovered = true;
        p.parse_fib(&fib(&[fig0_0_of(0x1A2D)]));
        p.parse_fib(&fib(&[fig0_0_of(0x1A2D)]));
        assert_eq!((p.ensemble.eid, p.ensemble.eid_sure), (Some(0x1A2D), false));
        p.recovered = false;
        p.parse_fib(&fib(&[fig0_0_of(0x1A2D)]));
        assert!(!p.ensemble.eid_sure);
        p.parse_fib(&fib(&[fig0_0_of(0x1A2D)]));
        assert!(p.ensemble.eid_sure);
    }

    /// The name of another multiplex on the channel, heard for a moment while
    /// the EId stays, is not the name of this one.
    #[test]
    fn the_name_of_another_multiplex_is_not_taken() {
        let name = |eid: u16, text: &str| {
            let mut v = fig1_1(eid, text);
            v[1] = 0x00;
            v
        };
        let mut p = FigParser::new();
        // (nor one that came before it was known whose it is)
        for _ in 0..2 {
            p.parse_fib(&fib(&[name(0x5D62, "MUX B")]));
        }
        assert_eq!(p.ensemble.label, None);
        for _ in 0..2 {
            p.parse_fib(&fib(&[fig0_0()]));
        }
        for _ in 0..2 {
            p.parse_fib(&fib(&[name(0x4D62, "MUX A")]));
        }
        for _ in 0..4 {
            p.parse_fib(&fib(&[name(0x5D62, "MUX B")]));
        }
        assert_eq!(p.ensemble.label.as_ref().map(|l| l.text.as_str()), Some("MUX A"));
        // its own new name is taken
        for _ in 0..2 {
            p.parse_fib(&fib(&[name(0x4D62, "MUX A2")]));
        }
        assert_eq!(p.ensemble.label.map(|l| l.text), Some("MUX A2".into()));
    }

    #[test]
    fn two_multiplexes_on_the_channel_are_told_by_their_eids() {
        // (two multiplexes, the one after the other, a few FIBs apart)
        let mut p = FigParser::new();
        for k in 0..40 {
            let eid = if k % 3 == 0 { 0x1A2C } else { 0x1A2B };
            p.parse_fib(&fib(&[fig0_0_of(eid)]));
            for _ in 0..5 {
                p.parse_fib(&fib(&[]));
            }
        }
        assert_eq!(p.cochannel, vec![0x1A2B, 0x1A2C]);
        // one of them alone for a while: still two
        for _ in 0..300 {
            p.parse_fib(&fib(&[fig0_0_of(0x1A2B)]));
            for _ in 0..5 {
                p.parse_fib(&fib(&[]));
            }
        }
        assert_eq!(p.cochannel, vec![0x1A2B, 0x1A2C]);
        // ...and for long: one multiplex again
        for _ in 0..700 {
            p.parse_fib(&fib(&[fig0_0_of(0x1A2B)]));
            for _ in 0..5 {
                p.parse_fib(&fib(&[]));
            }
        }
        assert!(p.cochannel.is_empty());
    }

    #[test]
    fn a_multiplex_given_a_new_eid_is_one_multiplex() {
        let mut p = FigParser::new();
        for k in 0..40 {
            p.parse_fib(&fib(&[fig0_0_of(if k < 20 { 0x1A2B } else { 0x1A2D })]));
        }
        assert!(p.cochannel.is_empty());
        assert_eq!(p.ensemble.eid, Some(0x1A2D));
    }

    /// FIG 0/2 with one DAB+ audio service on `subch`.
    fn fig0_2(sid: u16, subch: u8) -> Vec<u8> {
        vec![0x06, 0x02, (sid >> 8) as u8, sid as u8, 0x01, 0x3F, (subch << 2) | 0x02]
    }

    fn fig1_1(sid: u16, text: &str) -> Vec<u8> {
        let mut v = vec![0x20 | 21, 0x01, (sid >> 8) as u8, sid as u8];
        let mut t = text.as_bytes().to_vec();
        t.resize(16, b' ');
        v.extend_from_slice(&t);
        v.extend_from_slice(&[0xFF, 0x00]);
        v
    }

    /// FIG 0/0 announcing a reconfiguration: change flags, CIF count, occurrence change.
    fn fig0_0_announcing(flags: u8, cif: u16, occurrence: u8) -> Vec<u8> {
        vec![0x06, 0x00, 0x4D, 0x62, (flags << 6) | (cif / 250) as u8, (cif % 250) as u8, occurrence]
    }

    /// FIG 0/1 of one sub-channel of 96 kbps EEP 3-A (72 CU), of the next configuration if `next`.
    fn fig0_1(next: bool, id: u8, start: u16) -> Vec<u8> {
        vec![0x05, if next { 0x81 } else { 0x01 }, (id << 2) | (start >> 8) as u8, start as u8, 0x88, 72]
    }

    /// FIG 0/2 with one MP2 (`dabplus` false) or DAB+ service on `subch`, of the next configuration if `next`.
    fn fig0_2_of(next: bool, sid: u16, subch: u8, dabplus: bool) -> Vec<u8> {
        vec![
            0x06,
            if next { 0x82 } else { 0x02 },
            (sid >> 8) as u8,
            sid as u8,
            0x01,
            if dabplus { 0x3F } else { 0x00 },
            (subch << 2) | 0x02,
        ]
    }

    /// A reconfiguration announced in FIG 0/0 with its next configuration (C/N flag):
    /// taken as announced when it came twice, the current configuration stays until
    /// the switch, and at the switch (apply_next) the next one is the current one at
    /// once, the moved sub-channel and the new codec together.
    #[test]
    fn an_announced_reconfiguration_switches_at_once() {
        let mut p = FigParser::new();
        let now = fib(&[fig0_0(), fig0_1(false, 1, 0), fig0_2_of(false, 0x1111, 1, false)]);
        for _ in 0..3 {
            p.parse_fib(&now);
        }
        let announced = fib(&[fig0_0_announcing(3, 1000, 10), fig0_1(true, 1, 72), fig0_2_of(true, 0x1111, 1, true)]);
        p.parse_fib(&announced);
        assert_eq!((p.announced, p.cif_count), (None, Some(1000)), "once is not enough");
        p.parse_fib(&announced);
        assert_eq!(p.announced, Some(Announcement { flags: 3, occurrence: 10 }));
        assert_eq!(p.ensemble.subchannels[&1].start, 0);
        assert!(!p.ensemble.services[&0x1111].components[0].is_dabplus());
        let next = p.apply_next();
        assert_eq!(next.iter().map(|s| (s.id, s.start)).collect::<Vec<_>>(), [(1, 72)]);
        assert_eq!(p.ensemble.subchannels[&1].start, 72);
        assert!(p.ensemble.services[&0x1111].components[0].is_dabplus());
        // FIG 0/0 still carrying it after the switch: no second one
        p.parse_fib(&announced);
        p.parse_fib(&announced);
        assert_eq!(p.announced, None);
        // the current FIGs of the new configuration change nothing more
        p.parse_fib(&fib(&[fig0_0(), fig0_1(false, 1, 72), fig0_2_of(false, 0x1111, 1, true)]));
        assert_eq!(p.ensemble.subchannels[&1].start, 72);
        assert!(p.ensemble.services[&0x1111].components[0].is_dabplus());
    }

    /// The next configuration grouped otherwise each time (ODR-DabMux fills each
    /// FIB with what fits: FIG 0/1 with sub-channels 1 and 2, then 3 and 1, ...):
    /// its entries are counted one by one.
    #[test]
    fn a_next_configuration_in_other_groupings_is_taken() {
        let mut p = FigParser::new();
        let now = fib(&[fig0_0(), fig0_1(false, 1, 0), fig0_1(false, 2, 72), fig0_1(false, 3, 144)]);
        for _ in 0..3 {
            p.parse_fib(&now);
        }
        let two = |a: (u8, u16), b: (u8, u16)| {
            let (x, y) = (fig0_1(true, a.0, a.1), fig0_1(true, b.0, b.1));
            // one FIG 0/1 with both entries
            vec![0x09, 0x81, x[2], x[3], x[4], x[5], y[2], y[3], y[4], y[5]]
        };
        p.parse_fib(&fib(&[fig0_0_announcing(1, 0, 100), two((1, 300), (2, 372))]));
        p.parse_fib(&fib(&[fig0_0_announcing(1, 4, 100), two((3, 444), (1, 300))]));
        p.parse_fib(&fib(&[fig0_0_announcing(1, 8, 100), two((2, 372), (3, 444))]));
        let next = p.apply_next();
        assert_eq!(next.iter().map(|s| (s.id, s.start)).collect::<Vec<_>>(), [(1, 300), (2, 372), (3, 444)]);
        assert_eq!(p.ensemble.subchannels.values().map(|s| s.start).collect::<Vec<_>>(), [300, 372, 444]);
    }

    /// A FIG of the next configuration seen once (a corrupted FIB that passed its
    /// CRC) is not switched to; one recovered from earlier receptions sets no CIF count.
    #[test]
    fn a_next_configuration_seen_once_is_left_out() {
        let mut p = FigParser::new();
        let now = fib(&[fig0_0(), fig0_1(false, 1, 0), fig0_1(false, 2, 72)]);
        for _ in 0..3 {
            p.parse_fib(&now);
        }
        p.parse_fib(&fib(&[fig0_0_announcing(1, 20, 30), fig0_1(true, 1, 144)]));
        p.parse_fib(&fib(&[fig0_0_announcing(1, 24, 30), fig0_1(true, 2, 300)]));
        p.parse_fib(&fib(&[fig0_0_announcing(1, 28, 30), fig0_1(true, 2, 300)]));
        assert_eq!(p.announced, Some(Announcement { flags: 1, occurrence: 30 }));
        let next = p.apply_next();
        assert_eq!(next.iter().map(|s| (s.id, s.start)).collect::<Vec<_>>(), [(2, 300)]);
        assert_eq!((p.ensemble.subchannels[&1].start, p.ensemble.subchannels[&2].start), (0, 300));
        p.cif_count = None;
        p.recovered = true;
        p.parse_fib(&fib(&[fig0_0_announcing(1, 40, 50)]));
        assert_eq!(p.cif_count, None);
    }

    /// Linking changed on the multiplex as ODR-DabMux sends it (FIG0_6.cpp):
    /// the old set (LSN 123, FM) replaced by an international one whose FM
    /// part starts the database (C/N 0, key first) and whose DAB part goes on
    /// with it (C/N 1).
    #[test]
    fn changed_linking_is_taken_without_a_restart() {
        let mut p = FigParser::new();
        let old = vec![0x08, 0x06, 0xE1, 0x23, 0x22, 0x50, 0x01, 0x50, 0x01];
        for _ in 0..3 {
            p.parse_fib(&fib(&[fig0_0(), old.clone()]));
        }
        assert_eq!(p.ensemble.linkage.len(), 1);
        let fm = vec![0x0A, 0x06, 0xF1, 0x23, 0x22, 0xE0, 0x50, 0x01, 0xE0, 0x50, 0x01];
        let dab = vec![0x07, 0x86, 0xF1, 0x23, 0x01, 0xE1, 0x50, 0x02];
        p.parse_fib(&fib(&[fig0_0(), fm, dab]));
        let new = p.ensemble.linkage.iter().find(|l| l.international).expect("the new set");
        assert_eq!(new.key_sid, Some(0x5001));
        let ids: Vec<(u8, Option<u8>, u32)> = new.ids.iter().map(|i| (i.kind, i.ecc, i.id)).collect();
        assert_eq!(ids, vec![(1, Some(0xE0), 0x5001), (0, Some(0xE1), 0x5002)]);
        // (the old set is no longer sent but stays until it ages out)
        assert!(p.ensemble.linkage.iter().any(|l| !l.international));
    }

    /// Linking, frequencies and other ensembles no longer sent go after
    /// `LINKING_AGE` good FIBs; what is still repeated stays.
    #[test]
    fn linking_no_longer_sent_ages_out() {
        let mut p = FigParser::new();
        let link = vec![0x08, 0x06, 0xE1, 0x23, 0x22, 0x50, 0x01, 0x50, 0x01];
        // FM 107.6 and 89.1 of PI 5001, then 107.6 alone
        let fi_two = vec![0x08, 0x15, 0x00, 0x05, 0x50, 0x01, 0x82, 0xC9, 0x10];
        let fi_one = vec![0x07, 0x15, 0x00, 0x04, 0x50, 0x01, 0x81, 0xC9];
        let oe = vec![0x06, 0x18, 0x50, 0x01, 0x01, 0xE2, 0x22];
        p.parse_fib(&fib(&[fig0_0(), link, fi_two]));
        p.parse_fib(&fib(&[fig0_0(), oe]));
        let khz = |p: &FigParser| p.ensemble.frequency_info.iter().flat_map(|f| f.frequencies.iter().map(|x| x.khz)).collect::<Vec<_>>();
        assert_eq!(khz(&p), [89_100, 107_600]);
        let (empty, one) = (fib(&[fig0_0()]), fib(&[fig0_0(), fi_one]));
        // (the frequency information repeated every 4 s, nothing else)
        for n in 0..LINKING_AGE / 2 {
            p.parse_fib(if n % 500 == 0 { &one } else { &empty });
        }
        assert_eq!((p.ensemble.linkage.len(), p.ensemble.oe_services.len(), khz(&p).len()), (1, 1, 2));
        let rev = p.revision;
        for n in 0..LINKING_AGE / 2 + 128 {
            p.parse_fib(if n % 500 == 0 { &one } else { &empty });
        }
        assert!(p.ensemble.linkage.is_empty() && p.ensemble.oe_services.is_empty());
        assert_eq!(khz(&p), [107_600]);
        assert!(p.revision > rev);
    }

    /// A station switching between MP2 and DAB+ in the same sub-channel (seen on an Irish
    /// multiplex, 03.12): the new audio type is taken like any reconfiguration, when it comes
    /// twice, and then it is the one the service has.
    #[test]
    fn mp2_to_dab_plus_in_the_same_subchannel() {
        let mut p = FigParser::new();
        let mp2 = |sid: u16, subch: u8| vec![0x06, 0x02, (sid >> 8) as u8, sid as u8, 0x01, 0x00, (subch << 2) | 0x02];
        let old = fib(&[fig0_0(), mp2(0x1111, 1)]);
        for _ in 0..3 {
            p.parse_fib(&old);
        }
        let dabplus = |p: &FigParser| p.ensemble.services[&0x1111].components[0].is_dabplus();
        assert!(!dabplus(&p));
        let new = fib(&[fig0_0(), fig0_2(0x1111, 1)]);
        p.parse_fib(&new);
        assert!(!dabplus(&p), "once is not enough");
        p.parse_fib(&new);
        assert!(dabplus(&p));
        // and back
        p.parse_fib(&old);
        p.parse_fib(&old);
        assert!(!dabplus(&p));
    }

    #[test]
    fn service_moved_to_another_subchannel() {
        let mut p = FigParser::new();
        let old = fib(&[fig0_0(), fig0_2(0x1111, 1)]);
        for _ in 0..3 {
            p.parse_fib(&old);
        }
        let new = fib(&[fig0_0(), fig0_2(0x1111, 9)]);
        p.parse_fib(&new);
        let subch = |p: &FigParser| p.ensemble.services[&0x1111].components.iter().map(|c| c.subch_id).collect::<Vec<_>>();
        assert_eq!(subch(&p), vec![Some(1)], "once is not enough");
        p.parse_fib(&new);
        assert_eq!(subch(&p), vec![Some(9)]);
        assert_eq!(p.ensemble.services[&0x1111].primary().and_then(|c| c.subch_id), Some(9));
        // repetitions change nothing
        let rev = p.revision;
        p.parse_fib(&new);
        assert_eq!(p.revision, rev);
    }

    #[test]
    fn new_eid_starts_a_new_database() {
        let mut p = FigParser::new();
        let old = fib(&[fig0_0(), fig0_2(0x1111, 1)]);
        for _ in 0..3 {
            p.parse_fib(&old);
        }
        assert!(p.ensemble.services.contains_key(&0x1111));
        // FIG 0/0 with EId C1A5 twice, then the new service
        let new_eid = vec![0x05, 0x00, 0xC1, 0xA5, 0x00, 0x00];
        p.parse_fib(&fib(std::slice::from_ref(&new_eid)));
        assert_eq!(p.ensemble.eid, Some(0x4D62), "once is not enough");
        p.parse_fib(&fib(std::slice::from_ref(&new_eid)));
        assert_eq!(p.ensemble.eid, Some(0xC1A5));
        assert!(p.ensemble.services.is_empty());
        for _ in 0..2 {
            p.parse_fib(&fib(&[new_eid.clone(), fig0_2(0xD4A2, 1)]));
        }
        assert!(p.ensemble.services.contains_key(&0xD4A2) && !p.ensemble.services.contains_key(&0x1111));
    }

    #[test]
    fn removed_service_ages_out() {
        let mut p = FigParser::new();
        let both = fib(&[fig0_0(), fig0_2(0x1111, 1), fig0_2(0x2222, 2)]);
        let one = fib(&[fig0_0(), fig0_2(0x1111, 1)]);
        let filler = fib(&[fig0_0()]);
        for i in 0..5000 {
            p.parse_fib(if i % 10 == 0 { &both } else { &filler });
        }
        assert!(p.ensemble.services.contains_key(&0x2222));
        let rev = p.revision;
        let mut removed = None;
        for i in 0..5000 {
            p.parse_fib(if i % 10 == 0 { &one } else { &filler });
            if removed.is_none() && !p.ensemble.services.contains_key(&0x2222) {
                removed = Some(i);
            }
        }
        // the FIG 0/2 cycle is 10 FIBs: the 10 s minimum applies
        let n = removed.expect("service not removed") as u64;
        assert!(n + 10 > MIN_AGE && n < MIN_AGE + 80, "removed after {n} FIBs");
        assert!(p.ensemble.services.contains_key(&0x1111));
        assert!(p.revision > rev);
    }

    #[test]
    fn slow_cycle_ages_out_after_intervals() {
        let mut p = FigParser::new();
        let a = fib(&[fig0_0(), fig0_2(0x1111, 1)]);
        let b = fib(&[fig0_0(), fig0_2(0x2222, 2)]);
        let filler = fib(&[fig0_0()]);
        for i in 0..50_000 {
            p.parse_fib(match i % 1000 {
                0 => &a,
                500 => &b,
                _ => &filler,
            });
        }
        assert!(p.ensemble.services.contains_key(&0x2222));
        let mut removed = None;
        for i in 0..30_000 {
            p.parse_fib(if i % 1000 == 0 { &a } else { &filler });
            if removed.is_none() && !p.ensemble.services.contains_key(&0x2222) {
                removed = Some(i);
            }
        }
        // last sighting 500 FIBs before; 20 intervals of 1000 FIBs
        let n = removed.expect("service not removed") + 500;
        assert!((20_000..20_100).contains(&n), "removed {n} FIBs after the last sighting");
    }

    #[test]
    fn weak_reception_keeps_services() {
        let mut p = FigParser::new();
        let a = fib(&[fig0_0(), fig0_2(0x1111, 1)]);
        let b = fib(&[fig0_0(), fig0_2(0x2222, 2)]);
        let filler = fib(&[fig0_0()]);
        let mut rng = 12345u64;
        let mut confirmed = false;
        for i in 0..3_000_000u64 {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            // 90 % of the FIBs fail the CRC
            if (rng >> 33) % 10 != 0 {
                continue;
            }
            p.parse_fib(match i % 100 {
                0 => &a,
                50 => &b,
                _ => &filler,
            });
            let both = p.ensemble.services.contains_key(&0x1111) && p.ensemble.services.contains_key(&0x2222);
            if both {
                confirmed = true;
            } else {
                assert!(!confirmed, "service lost after {i} FIBs");
            }
        }
        assert!(confirmed);
    }

    #[test]
    fn labels_do_not_resurrect_removed_service() {
        let mut p = FigParser::new();
        let label = fib(&[fig1_1(0x3333, "Gone"), fig0_2(0x1111, 1)]);
        let svc = fib(&[fig0_0(), fig0_2(0x3333, 3)]);
        // a label without FIG 0/2 creates the service for a while only
        for _ in 0..(AGE_UNKNOWN + 200) {
            p.parse_fib(&label);
        }
        assert!(!p.ensemble.services.contains_key(&0x3333));
        assert!(p.ensemble.services.contains_key(&0x1111));
        // back when FIG 0/2 confirms it again
        p.parse_fib(&svc);
        assert!(!p.ensemble.services.contains_key(&0x3333));
        p.parse_fib(&svc);
        assert!(p.ensemble.services.contains_key(&0x3333));
        // (a label counts once received twice)
        p.parse_fib(&label);
        p.parse_fib(&label);
        assert_eq!(p.ensemble.services[&0x3333].label.as_ref().map(|l| l.text.trim()), Some("Gone"));
    }

    /// A corrupted FIB that passed its CRC: random letters in place of a label.
    #[test]
    fn a_label_is_taken_when_received_twice() {
        let mut p = FigParser::new();
        let label = |p: &FigParser, sid: u32| p.ensemble.services.get(&sid).and_then(|s| s.label.as_ref()).map(|l| l.text.clone());
        for _ in 0..2 {
            p.parse_fib(&fib(&[fig0_0(), fig0_2(0x1111, 1)]));
        }
        let good = fib(&[fig1_1(0x1111, "Radio Alfa")]);
        p.parse_fib(&good);
        assert_eq!(label(&p, 0x1111), None);
        p.parse_fib(&good);
        assert_eq!(label(&p, 0x1111).as_deref(), Some("Radio Alfa"));
        let mut bad = fig1_1(0x1111, "Radio Alfa");
        bad[5] = 0xE3;
        bad[8] = 0xAB;
        let bad = fib(&[bad]);
        // once between good ones, again and again: never taken
        for _ in 0..3 {
            p.parse_fib(&bad);
            assert_eq!(label(&p, 0x1111).as_deref(), Some("Radio Alfa"));
            p.parse_fib(&good);
        }
        // a new name on air: taken the second time
        let new = fib(&[fig1_1(0x1111, "Radio Beta")]);
        p.parse_fib(&new);
        assert_eq!(label(&p, 0x1111).as_deref(), Some("Radio Alfa"));
        p.parse_fib(&new);
        assert_eq!(label(&p, 0x1111).as_deref(), Some("Radio Beta"));
        // a made-up SId of one corrupted FIB brings no service
        p.parse_fib(&fib(&[fig1_1(0x7777, "Xq")]));
        assert!(!p.ensemble.services.contains_key(&0x7777));
        // the ensemble label as well
        let ens = |text: &str| {
            let mut v = vec![0x20 | 21, 0x00, 0x4D, 0x62];
            let mut t = text.as_bytes().to_vec();
            t.resize(16, b' ');
            v.extend_from_slice(&t);
            v.extend_from_slice(&[0xFF, 0x00]);
            fib(&[v])
        };
        p.parse_fib(&ens("Mux Test"));
        assert!(p.ensemble.label.is_none());
        p.parse_fib(&ens("Mux Test"));
        p.parse_fib(&ens("Mux T\u{7f}st"));
        assert_eq!(p.ensemble.label.as_ref().map(|l| l.text.as_str()), Some("Mux Test"));
    }

    #[test]
    fn an_announcement_ends_when_no_longer_switched() {
        let mut p = FigParser::new();
        // FIG 0/19: cluster 1, road traffic flash (asw bit 1), sub-channel 5
        let on = vec![0x05, 19, 0x01, 0x00, 0x02, 0x05];
        p.parse_fib(&fib(&[fig0_0(), on.clone()]));
        assert_eq!(p.ensemble.announcements.get(&1).map(|a| (a.asw, a.subch_id)), Some((2, 5)));
        // still switched: stays
        for _ in 0..600 {
            p.parse_fib(&fib(&[fig0_0()]));
        }
        p.parse_fib(&fib(&[fig0_0(), on]));
        for _ in 0..600 {
            p.parse_fib(&fib(&[fig0_0()]));
        }
        assert!(p.ensemble.announcements.contains_key(&1));
        // no FIG 0/19 any more (and no closing asw 0): over after about 10 s of FIC
        for _ in 0..1400 {
            p.parse_fib(&fib(&[fig0_0()]));
        }
        assert!(p.ensemble.announcements.is_empty());
    }

    #[test]
    fn static_and_dynamic_programme_types_kept_apart() {
        let mut p = FigParser::new();
        for _ in 0..2 {
            p.parse_fib(&fib(&[fig0_0(), fig0_2(0x1111, 1), fig0_2(0x2222, 2)]));
        }
        // FIG 0/17: 0x1111 static 7, then dynamic 21; 0x2222 dynamic 3 only
        let fig17 = |sid: u16, dynamic: bool, pty: u8| vec![0x05, 0x11, (sid >> 8) as u8, sid as u8, if dynamic { 0x80 } else { 0 }, pty];
        for _ in 0..3 {
            p.parse_fib(&fib(&[fig17(0x1111, false, 7), fig17(0x1111, true, 21), fig17(0x2222, true, 3)]));
        }
        let s = &p.ensemble.services[&0x1111];
        assert_eq!((s.pty, s.pty_dynamic, s.pty_now), (Some(7), false, Some(21)));
        let s = &p.ensemble.services[&0x2222];
        assert_eq!((s.pty, s.pty_dynamic, s.pty_now), (Some(3), true, Some(3)));
        // the item's PTY no longer sent: gone after a while, the static one stays
        for _ in 0..(AGE_UNKNOWN + 200) {
            p.parse_fib(&fib(&[fig0_0(), fig0_2(0x1111, 1), fig0_2(0x2222, 2), fig17(0x1111, false, 7)]));
        }
        let s = &p.ensemble.services[&0x1111];
        assert_eq!((s.pty, s.pty_now), (Some(7), None));
    }
}
