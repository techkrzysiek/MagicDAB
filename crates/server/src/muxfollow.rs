//! Following the station heard to another multiplex on the move (a car): the
//! same station (the same SId, or one hard-linked to it by FIG 0/6) on another
//! multiplex, as earlier scans (the station list), FIG 0/24 and FIG 0/21 of the
//! multiplex heard name it; when none of those plays, the multiplexes with a
//! transmitter near here (the transmitter list) get a look, and after them a
//! quick pass through the band (`SCAN_SYNC` a channel), at most once in
//! `SWEEP_EVERY` at one place. Audio that breaks up without stopping
//! (`CHOPPY_SHARE` of `CHOPPY_WINDOW` missing), or a weak signal that still
//! plays (`WEAK_SNR` on average), is a reason too: the others known and
//! nearby are tried, one taken only with `BETTER_BY` more SNR, the one heard
//! last; when none was better that is not tried again for a while there
//! (`CHOPPY_HOLD_MIN`, doubling).
//!
//! One tuner hears one multiplex at a time: a look at another one is a gap in
//! the audio. So the other multiplexes are only tried when the audio is gone
//! (`LOSS`), or when the memory of places says that here the one heard fails
//! and another one plays. The candidates are tried best first: what was heard
//! here before (the memory of places, cells of about a kilometre), else the
//! transmitter list (the strongest transmitter of that multiplex at this
//! position, free space and ERP), else the order of the list. A candidate gets
//! `TRY_SYNC` to synchronise and `TRY_AUDIO` to play; when none plays, the best
//! one stays tuned and the round is tried again after a pause that grows
//! (`PAUSE_MIN`..`PAUSE_MAX`): in a valley without any signal the tuner does not
//! hop the whole time.
//!
//! The logic here knows nothing of the radio: radio/follow.rs gives it what it
//! observes (`Obs`), the ranked candidates when it asks for them, and tunes.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Audio missing this long (from `SETTLE` after tuning on): other multiplexes are tried.
pub const LOSS: Duration = Duration::from_millis(2000);
/// After tuning, this long before the audio is judged.
pub const SETTLE: Duration = Duration::from_secs(4);
/// A candidate not synchronised by then is left (the multiplex is not there).
pub const TRY_SYNC: Duration = Duration::from_millis(2500);
/// A candidate synchronised but without the station's audio by then is left.
pub const TRY_AUDIO: Duration = Duration::from_secs(7);
/// A candidate synchronised this long whose station list lacks the station
/// is left at once (a look at one nearby, an old station list).
pub const ABSENT_AFTER: Duration = Duration::from_millis(1500);
/// A channel of the quick pass through the band not synchronised by then is
/// left (a multiplex synchronises in 0.2 to 0.4 s, a weak one in about a second).
pub const SCAN_SYNC: Duration = Duration::from_millis(1100);
/// The quick pass again only after this long, or `SWEEP_KM` further on.
pub const SWEEP_EVERY: Duration = Duration::from_secs(120);
pub const SWEEP_KM: f64 = 3.0;
/// The pass only once the audio has been gone this long (not in the first
/// round after a loss: a multiplex that breaks up comes back in seconds).
pub const SWEEP_AFTER: Duration = Duration::from_secs(6);
/// Audio that breaks up: this share of `CHOPPY_WINDOW` without it (a moment
/// counts as without it when the last audio is older than `CHOPPY_MISSING`).
pub const CHOPPY_WINDOW: Duration = Duration::from_secs(20);
pub const CHOPPY_SHARE: f32 = 0.2;
pub const CHOPPY_MISSING: Duration = Duration::from_millis(500);
/// A signal this weak on average over `CHOPPY_WINDOW` (SNR, dB), the audio
/// still playing, is a reason to look for a better multiplex: one is taken
/// only with `BETTER_BY` dB more (a look costs a gap of a few seconds).
pub const WEAK_SNR: f32 = 7.0;
pub const BETTER_BY: f32 = 3.0;
/// Nothing better than the one breaking up: not looked for again there for
/// this long, doubling up to `CHOPPY_HOLD_MAX`, or `CHOPPY_KM` further on.
pub const CHOPPY_HOLD_MIN: Duration = Duration::from_secs(60);
pub const CHOPPY_HOLD_MAX: Duration = Duration::from_secs(480);
pub const CHOPPY_KM: f64 = 2.0;
/// Pauses between rounds when no candidate plays: from this, doubling, up to `PAUSE_MAX`.
pub const PAUSE_MIN: Duration = Duration::from_secs(5);
pub const PAUSE_MAX: Duration = Duration::from_secs(40);
/// After a switch, no switch planned by the memory of places for this long.
pub const MIN_STAY: Duration = Duration::from_secs(45);
/// A multiplex that failed within `FAILED_KM` of here is tried last for this long.
pub const FAILED_HOLD: Duration = Duration::from_secs(180);
pub const FAILED_KM: f64 = 2.0;
/// The memory of places: a note every this often while the audio plays.
pub const NOTE_EVERY: Duration = Duration::from_secs(5);
/// While the audio plays, the memory of places is asked at most this often.
pub const PLAN_EVERY: Duration = Duration::from_secs(20);
/// Steps further apart than this: the station was not heard in between (the
/// radio asks only while someone listens), the watch starts again.
pub const RESUME_AFTER: Duration = Duration::from_secs(3);

/// Why a multiplex carries the station followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Why {
    /// The multiplex the listener chose.
    Chosen,
    /// The same SId (station list of earlier scans).
    SameSid,
    /// A SId hard-linked to it (FIG 0/6).
    HardLink,
    /// Named by FIG 0/24 (other ensembles) of the multiplex heard.
    OtherEnsemble,
    /// The server map: MagicDAB servers have it on this multiplex, with a
    /// transmitter or a server receiving it near here (followhints.rs).
    Map,
    /// Not known to carry it, but a multiplex of the same name as one that
    /// does (a regional variant of the network: "Polskie Radio" on 11B and on
    /// 11A) with a transmitter near here: the first of the looks.
    SameName,
    /// Not known to carry it: a transmitter near here (the transmitter list),
    /// looked at last, when nothing known plays.
    Nearby,
    /// Not known at all: a channel of the quick pass through the band.
    Scan,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub channel: String,
    pub eid: u16,
    /// The station's SId there.
    pub sid: u32,
    pub why: Why,
    /// Ranking: higher first (`rank`).
    pub score: f32,
    /// What the ranking went by, for the log and the page.
    pub basis: String,
}

impl Candidate {
    pub fn mux(&self) -> (String, u16) {
        (self.channel.clone(), self.eid)
    }
}

/// What the radio observes, every time it asks.
#[derive(Clone, Debug)]
pub struct Obs {
    pub now: Instant,
    /// The multiplex tuned and its EId (None until the FIC told it).
    pub channel: String,
    pub eid: Option<u16>,
    /// The station heard (its SId on this multiplex).
    pub sid: u32,
    pub tuned_for: Duration,
    pub synced: bool,
    /// Since the last audio frame of the station (None: none since tuning).
    pub audio_age: Option<Duration>,
    pub snr: f32,
    /// The position (GPS), if known.
    pub pos: Option<(f64, f64)>,
    /// Synchronised, and the multiplex's station list has not the station.
    pub absent: bool,
}

impl Obs {
    /// How long the audio has been missing (since tuning when none came yet).
    fn gap(&self) -> Duration {
        self.audio_age.unwrap_or(self.tuned_for)
    }
    fn playing(&self) -> bool {
        self.audio_age.is_some_and(|a| a < Duration::from_millis(1000))
    }
}

/// What the follower wants the radio to do.
#[derive(Debug, PartialEq)]
pub enum Step {
    Nothing,
    /// Rank the candidates of the station followed (`start` with them).
    NeedList,
    Tune(Candidate),
}

#[derive(Debug)]
enum State {
    /// Listening: the audio plays, or the tuning settles.
    Watch,
    /// Tuned to `list[i]` at `since`, waiting for its audio.
    Try { list: Vec<Candidate>, i: usize, since: Instant },
    /// No candidate played: the best one is tuned, the next round after `until`.
    Wait { until: Instant },
}

/// A switch, for the log and the page.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Switch {
    pub from: String,
    pub to: String,
    pub sid: u32,
    pub why: Why,
    pub basis: String,
    /// Seconds of audio missing until it played again (None: not yet).
    pub gap_s: Option<f32>,
    pub planned: bool,
}

pub struct Follower {
    state: State,
    /// The station followed: the multiplex and SId the listener chose.
    chosen: Option<(String, u32)>,
    last_switch: Option<Instant>,
    /// When the audio was last heard before a search began (the gap of a switch).
    lost_at: Option<Instant>,
    /// Multiplexes that failed: when and where.
    failed: Vec<((String, u16), Instant, Option<(f64, f64)>)>,
    last_note: Option<Instant>,
    plan_checked: Option<Instant>,
    /// Since when the station is watched (a choice, or listened to again):
    /// audio missed before is no loss.
    watch_from: Option<Instant>,
    last_step: Option<Instant>,
    /// The pause before the next round (zero: no round failed yet).
    pause: Duration,
    /// The last quick pass through the band: when and where.
    swept: Option<(Instant, Option<(f64, f64)>)>,
    /// Moments of the audio watched (`CHOPPY_WINDOW`): without it or not.
    samples: std::collections::VecDeque<(Instant, bool, f32)>,
    /// The round runs because the audio broke up (it still plays now and then).
    choppy_round: bool,
    /// After a round for audio breaking up found nothing better: not again
    /// before then, there; and the hold the next time.
    choppy_hold: Option<(Instant, Option<(f64, f64)>)>,
    choppy_backoff: Duration,
    /// In such a round: the SNR another multiplex must have to be taken.
    need_snr: Option<f32>,
    pub places: Places,
    /// The last switches (the newest last).
    pub switches: Vec<Switch>,
    pending: Option<Switch>,
}

impl Default for Follower {
    fn default() -> Self {
        Follower {
            state: State::Watch,
            chosen: None,
            last_switch: None,
            lost_at: None,
            failed: Vec::new(),
            last_note: None,
            plan_checked: None,
            watch_from: None,
            last_step: None,
            pause: Duration::ZERO,
            swept: None,
            samples: std::collections::VecDeque::new(),
            choppy_round: false,
            choppy_hold: None,
            choppy_backoff: Duration::ZERO,
            need_snr: None,
            places: Places::default(),
            switches: Vec::new(),
            pending: None,
        }
    }
}

impl Follower {
    pub fn with_places(places: Places) -> Self {
        Follower { places, ..Default::default() }
    }

    /// The listener chose a station (or tuned by hand): that one is followed
    /// from now on, a search going on ends.
    pub fn chose(&mut self, channel: &str, sid: u32) {
        if self.chosen.as_ref().is_some_and(|(c, s)| c == channel && *s == sid) && matches!(self.state, State::Watch) {
            return;
        }
        self.chosen = Some((channel.to_string(), sid));
        self.state = State::Watch;
        self.lost_at = None;
        self.pending = None;
        self.pause = Duration::ZERO;
        self.watch_from = None;
    }

    /// Nothing followed (no station heard, the follower switched off).
    pub fn stop(&mut self) {
        self.chosen = None;
        self.state = State::Watch;
        self.lost_at = None;
        self.pending = None;
    }

    pub fn chosen(&self) -> Option<&(String, u32)> {
        self.chosen.as_ref()
    }

    /// Searching (a candidate tried, or waiting for the next round).
    pub fn searching(&self) -> bool {
        !matches!(self.state, State::Watch)
    }

    /// What to do now. `Step::NeedList` asks for the ranked candidates (`start`).
    pub fn step(&mut self, o: &Obs) -> Step {
        if self.chosen.is_none() {
            return Step::Nothing;
        }
        // (the station chosen while another was decoded, or listened to again
        // after nobody did: its audio is judged from now, not from long ago)
        if self.last_step.is_none_or(|t| o.now.duration_since(t) > RESUME_AFTER) {
            self.watch_from = None;
        }
        self.last_step = Some(o.now);
        let from = o.now.duration_since(*self.watch_from.get_or_insert(o.now));
        let o = &Obs { tuned_for: o.tuned_for.min(from), audio_age: o.audio_age.filter(|a| *a <= from), ..o.clone() };
        self.note(o);
        if matches!(self.state, State::Watch) {
            self.sample(o);
        } else {
            self.samples.clear();
        }
        match &mut self.state {
            State::Watch => {
                // audio that breaks up all the time, or a weak signal: elsewhere, if
                // anything is better
                if o.gap() < LOSS && self.choppy(o) {
                    let (share, snr) = (self.missing_share(), self.mean_snr());
                    log::info!(
                        "follow: on {} {:.0} % of the audio missing in 20 s, SNR {snr:.1} dB on average: a look for a better one",
                        o.channel,
                        share * 100.0
                    );
                    self.samples.clear();
                    self.choppy_round = true;
                    self.need_snr = Some(snr + BETTER_BY);
                    self.lost_at = Some(o.now);
                    return Step::NeedList;
                }
                if o.playing() {
                    self.lost_at = None;
                    // a switch planned by the memory of places (looked at now and then)
                    let due = self.last_switch.is_none_or(|t| o.now.duration_since(t) >= MIN_STAY)
                        && self.plan_checked.is_none_or(|t| o.now.duration_since(t) >= PLAN_EVERY);
                    if due && self.places.fails_here(o) {
                        self.plan_checked = Some(o.now);
                        return Step::NeedList;
                    }
                    return Step::Nothing;
                }
                if o.tuned_for < SETTLE || o.gap() < LOSS {
                    return Step::Nothing;
                }
                // the audio is gone: elsewhere
                self.lost_at.get_or_insert(o.now - o.gap());
                self.fail(o);
                Step::NeedList
            }
            State::Try { list, i, since } => {
                let tried = o.now.duration_since(*since);
                let c = list[*i].clone();
                if o.playing() && o.channel == c.channel {
                    // (a look for a better one: another one plays, but not better)
                    let from = self.pending.as_ref().map(|s| s.from.clone());
                    if let Some(min) = self.need_snr.filter(|m| o.snr < *m && from.as_deref() != Some(c.channel.as_str())) {
                        log::info!("follow: {} plays the station, SNR {:.1} dB, not the {min:.1} dB wanted", c.channel, o.snr);
                        self.skip(o);
                        return self.next(o);
                    }
                    self.success(o, &c);
                    return Step::Nothing;
                }
                // (not there at all: no waiting for its audio, and no bad mark of
                // the place, the reception was fine)
                if o.absent && o.synced && o.channel == c.channel && tried >= ABSENT_AFTER {
                    self.skip(o);
                    return self.next(o);
                }
                let sync = if c.why == Why::Scan { SCAN_SYNC } else { TRY_SYNC };
                if (!o.synced && tried >= sync) || tried >= TRY_AUDIO {
                    // (only a multiplex known to carry the station is a bad mark of the place)
                    if matches!(c.why, Why::SameName | Why::Nearby | Why::Scan) {
                        self.skip(o);
                    } else {
                        self.fail(o);
                    }
                    return self.next(o);
                }
                Step::Nothing
            }
            State::Wait { until } => {
                let due = o.now >= *until;
                if o.playing() {
                    // the one tuned came back by itself
                    log::info!(
                        "follow: the station plays again on {}{}",
                        o.channel,
                        self.lost_at
                            .map(|t| format!(", audio back after {:.1} s", o.now.duration_since(t).as_secs_f32()))
                            .unwrap_or_default()
                    );
                    self.state = State::Watch;
                    self.lost_at = None;
                    self.pending = None;
                    self.pause = Duration::ZERO;
                    return Step::Nothing;
                }
                if due {
                    return Step::NeedList;
                }
                Step::Nothing
            }
        }
    }

    /// The ranked candidates (`rank`), the multiplex heard among them or not:
    /// the first one to try, if any.
    pub fn start(&mut self, o: &Obs, mut list: Vec<Candidate>) -> Option<Candidate> {
        let choppy = std::mem::take(&mut self.choppy_round);
        if !choppy {
            self.need_snr = None;
        }
        let planned = matches!(self.state, State::Watch) && o.playing() && !choppy;
        if choppy {
            // (the audio still comes now and then: no pass through the band, and
            // when nothing else is there it stays as it is)
            list.retain(|c| c.why != Why::Scan);
            if !list.iter().any(|c| c.channel != o.channel) {
                self.hold_choppy(o);
                self.lost_at = None;
                return None;
            }
        }
        // the quick pass through the band: not in a planned switch, and once in a
        // while at one place (in a valley without signal the tuner rests between)
        let sweep = !planned
            && !choppy
            && self.lost_at.is_some_and(|t| o.now.duration_since(t) >= SWEEP_AFTER)
            && self.swept.is_none_or(|(t, p)| {
                o.now.duration_since(t) >= SWEEP_EVERY || matches!((p, o.pos), (Some(a), Some(b)) if km(a, b) >= SWEEP_KM)
            });
        if !sweep {
            list.retain(|c| c.why != Why::Scan);
        } else if list.iter().any(|c| c.why == Why::Scan) {
            self.swept = Some((o.now, o.pos));
        }
        // (a look nearby that gave nothing near here lately: not again for a
        // while, every round would hop through them; the pass has its own pace)
        let gave_nothing: Vec<bool> =
            list.iter().map(|c| matches!(c.why, Why::SameName | Why::Nearby) && self.failed_here(&c.mux(), o)).collect();
        let mut gave = gave_nothing.into_iter();
        list.retain(|_| !gave.next().unwrap_or(false));
        // (multiplexes that failed near here lately go last)
        for c in &mut list {
            if self.failed_here(&c.mux(), o) {
                c.score -= 1000.0;
                c.basis.push_str(", failed here lately");
            }
        }
        list.sort_by(|a, b| b.score.total_cmp(&a.score));
        if choppy {
            self.choppy_round = true;
        }
        let mux = (o.channel.clone(), o.eid.unwrap_or(0));
        if planned {
            // only to one the memory says plays here, and better than this one;
            // this one last, to come back to when they do not play after all
            let here = self.places.rating(o.pos, &mux);
            let mut better: Vec<Candidate> = list
                .iter()
                .filter(|c| {
                    c.channel != o.channel
                        && self.places.rating(o.pos, &c.mux()).is_some_and(|r| r > 0.5 && here.is_none_or(|h| r > h + 0.3))
                })
                .take(2)
                .cloned()
                .collect();
            if better.is_empty() {
                return None;
            }
            let back = list.iter().find(|c| c.channel == o.channel).cloned().unwrap_or(Candidate {
                channel: o.channel.clone(),
                eid: o.eid.unwrap_or(0),
                sid: o.sid,
                why: Why::Chosen,
                score: 0.0,
                basis: "back".into(),
            });
            better.push(back);
            log::info!("follow: the memory of places plans {} ({})", better[0].channel, better[0].basis);
            let first = better[0].clone();
            self.begin(o, better, true);
            return Some(first);
        }
        // the multiplex heard is tried last (it just failed), unless it is all there is
        if let Some(p) = list.iter().position(|c| c.channel == o.channel) {
            let c = list.remove(p);
            list.push(c);
        }
        if list.is_empty() || (list.len() == 1 && list[0].channel == o.channel) {
            self.wait(o, list.first().cloned());
            return None;
        }
        let first = list[0].clone();
        self.begin(o, list, false);
        Some(first)
    }

    fn begin(&mut self, o: &Obs, list: Vec<Candidate>, planned: bool) {
        let first = &list[0];
        self.pending = Some(Switch {
            from: o.channel.clone(),
            to: first.channel.clone(),
            sid: first.sid,
            why: first.why,
            basis: first.basis.clone(),
            gap_s: None,
            planned,
        });
        self.state = State::Try { list, i: 0, since: o.now };
    }

    /// The next candidate, or a pause on the best one.
    fn next(&mut self, o: &Obs) -> Step {
        let (c, best) = match &mut self.state {
            State::Try { list, i, since } => {
                *i += 1;
                *since = o.now;
                // (the wait is on the best one known to carry the station, never on a
                // look nearby or a channel of the pass, which gave nothing)
                let best = list.iter().find(|c| !matches!(c.why, Why::SameName | Why::Nearby | Why::Scan)).cloned();
                (list.get(*i).cloned(), best)
            }
            _ => return Step::Nothing,
        };
        if let Some(c) = c {
            if let Some(p) = &mut self.pending {
                p.to = c.channel.clone();
                p.sid = c.sid;
                p.why = c.why;
                p.basis = c.basis.clone();
            }
            return Step::Tune(c);
        }
        self.wait(o, best.clone());
        match best {
            Some(b) if b.channel != o.channel => Step::Tune(Candidate { basis: format!("waiting there: {}", b.basis), ..b }),
            _ => Step::Nothing,
        }
    }

    /// Audio watched: a moment with it or without it (from SETTLE after tuning on).
    fn sample(&mut self, o: &Obs) {
        if o.tuned_for < SETTLE {
            self.samples.clear();
            return;
        }
        self.samples.push_back((o.now, o.audio_age.is_none_or(|a| a > CHOPPY_MISSING), o.snr));
        while self.samples.front().is_some_and(|(t, _, _)| o.now.duration_since(*t) > CHOPPY_WINDOW) {
            self.samples.pop_front();
        }
    }

    fn missing_share(&self) -> f32 {
        let missing = self.samples.iter().filter(|s| s.1).count();
        missing as f32 / self.samples.len().max(1) as f32
    }

    fn mean_snr(&self) -> f32 {
        self.samples.iter().map(|s| s.2).sum::<f32>() / self.samples.len().max(1) as f32
    }

    /// The audio broke up much of the last `CHOPPY_WINDOW`, or the signal was
    /// weak (all of it watched), and no hold says not to look now.
    fn choppy(&self, o: &Obs) -> bool {
        let watched = self.samples.front().is_some_and(|(t, _, _)| o.now.duration_since(*t) >= CHOPPY_WINDOW - Duration::from_secs(1));
        let held =
            self.choppy_hold.is_some_and(|(until, p)| o.now < until && !matches!((p, o.pos), (Some(a), Some(b)) if km(a, b) >= CHOPPY_KM));
        watched && !held && (self.missing_share() >= CHOPPY_SHARE || self.mean_snr() < WEAK_SNR)
    }

    fn hold_choppy(&mut self, o: &Obs) {
        self.choppy_backoff = if self.choppy_backoff.is_zero() { CHOPPY_HOLD_MIN } else { (self.choppy_backoff * 2).min(CHOPPY_HOLD_MAX) };
        self.choppy_hold = Some((o.now + self.choppy_backoff, o.pos));
        log::info!("follow: the next look for a better one in {} s", self.choppy_backoff.as_secs());
    }

    fn wait(&mut self, o: &Obs, best: Option<Candidate>) {
        self.need_snr = None;
        if std::mem::take(&mut self.choppy_round) {
            self.hold_choppy(o);
        }
        // (the pause grows round by round until something plays)
        let pause = if self.pause.is_zero() { PAUSE_MIN } else { (self.pause * 2).min(PAUSE_MAX) };
        self.pause = pause;
        log::info!(
            "follow: no multiplex plays the station here, {} stays tuned, another round in {} s",
            best.as_ref().map_or(o.channel.as_str(), |b| b.channel.as_str()),
            pause.as_secs()
        );
        self.state = State::Wait { until: o.now + pause };
    }

    fn success(&mut self, o: &Obs, c: &Candidate) {
        let gap = self.lost_at.map(|t| o.now.duration_since(t).as_secs_f32());
        // (a look for a better one: back on the one that broke up, nothing better
        // there; a hold before the next look)
        self.need_snr = None;
        if std::mem::take(&mut self.choppy_round) {
            if self.pending.as_ref().is_some_and(|s| s.from == c.channel) {
                log::info!("follow: nothing better than {} here, back on it", c.channel);
                self.pending = None;
                self.hold_choppy(o);
            } else {
                self.choppy_backoff = Duration::ZERO;
                self.choppy_hold = None;
            }
        }
        if let Some(mut s) = self.pending.take() {
            s.to = c.channel.clone();
            s.sid = c.sid;
            s.gap_s = if s.planned { Some(o.tuned_for.as_secs_f32()) } else { gap };
            log::info!(
                "follow: {} -> {} plays the station{} ({}{})",
                s.from,
                s.to,
                if s.planned { " (planned by the memory of places)" } else { "" },
                c.basis,
                s.gap_s.map(|g| format!(", audio back after {g:.1} s")).unwrap_or_default()
            );
            self.switches.push(s);
            self.trim();
        }
        self.state = State::Watch;
        self.lost_at = None;
        self.pause = Duration::ZERO;
        self.last_switch = Some(o.now);
        // (as heard: a channel of the pass has no EId before)
        self.places.note(o.pos, &(o.channel.clone(), o.eid.unwrap_or(c.eid)), true, o.snr);
    }

    fn fail(&mut self, o: &Obs) {
        let mux = (o.channel.clone(), o.eid.unwrap_or(0));
        self.places.note(o.pos, &mux, false, o.snr);
        self.skip(o);
    }

    /// Tried last near here for a while, the memory of places untouched.
    fn skip(&mut self, o: &Obs) {
        let mux = (o.channel.clone(), o.eid.unwrap_or(0));
        self.failed.retain(|(_, t, _)| o.now.duration_since(*t) < FAILED_HOLD);
        self.failed.push((mux, o.now, o.pos));
    }

    fn failed_here(&self, mux: &(String, u16), o: &Obs) -> bool {
        self.failed.iter().any(|(m, t, p)| {
            m.0 == mux.0
                && o.now.duration_since(*t) < FAILED_HOLD
                && match (p, o.pos) {
                    (Some(a), Some(b)) => km(*a, b) < FAILED_KM,
                    _ => true,
                }
        })
    }

    /// The memory of places: how the multiplex heard does here.
    fn note(&mut self, o: &Obs) {
        if !matches!(self.state, State::Watch) || o.tuned_for < SETTLE {
            return;
        }
        if self.last_note.is_some_and(|t| o.now.duration_since(t) < NOTE_EVERY) {
            return;
        }
        self.last_note = Some(o.now);
        let ok = o.playing();
        if ok || o.gap() >= LOSS {
            self.places.note(o.pos, &(o.channel.clone(), o.eid.unwrap_or(0)), ok, o.snr);
        }
    }

    fn trim(&mut self) {
        if self.switches.len() > 50 {
            self.switches.drain(..self.switches.len() - 50);
        }
    }
}

/// Distance in km (haversine).
pub fn km(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, lo1, la2, lo2) = (a.0.to_radians(), a.1.to_radians(), b.0.to_radians(), b.1.to_radians());
    let h = ((la2 - la1) / 2.0).sin().powi(2) + la1.cos() * la2.cos() * ((lo2 - lo1) / 2.0).sin().powi(2);
    6371.0 * 2.0 * h.sqrt().asin()
}

/// The memory of places: per cell of about a kilometre (0.01° of latitude, the
/// longitude scaled to the same width), per multiplex, how often its audio
/// played there and how often it was gone.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Places {
    /// "lat_cell,lon_cell" -> "channel/EId" -> record.
    pub cells: HashMap<String, HashMap<String, PlaceRecord>>,
    #[serde(skip)]
    pub dirty: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlaceRecord {
    pub ok: u32,
    pub bad: u32,
    pub snr: f32,
    pub last: i64,
}

/// Notes kept per cell and multiplex (older ones weigh less once there are many).
const PLACE_MAX: u32 = 20;
/// Cells kept in all (the oldest go).
const PLACES_MAX: usize = 20_000;

fn cell(p: (f64, f64)) -> (i64, i64) {
    let lat = (p.0 * 100.0).floor() as i64;
    let w = 0.01 / p.0.to_radians().cos().max(0.2);
    (lat, (p.1 / w).floor() as i64)
}

fn mux_key(m: &(String, u16)) -> String {
    format!("{}/{:04X}", m.0, m.1)
}

impl Places {
    pub fn note(&mut self, pos: Option<(f64, f64)>, mux: &(String, u16), ok: bool, snr: f32) {
        let Some(p) = pos else { return };
        let (a, b) = cell(p);
        let r = self.cells.entry(format!("{a},{b}")).or_default().entry(mux_key(mux)).or_default();
        if ok {
            r.ok += 1;
            r.snr = if r.ok == 1 { snr } else { r.snr * 0.7 + snr * 0.3 };
        } else {
            r.bad += 1;
        }
        if r.ok + r.bad > PLACE_MAX {
            // halve: the newer notes weigh more
            r.ok = r.ok.div_ceil(2);
            r.bad = r.bad.div_ceil(2);
        }
        r.last = crate::servicelist::now();
        self.dirty = true;
        if self.cells.len() > PLACES_MAX {
            let oldest = self
                .cells
                .iter()
                .map(|(k, v)| (k.clone(), v.values().map(|r| r.last).max().unwrap_or(0)))
                .min_by_key(|(_, t)| *t)
                .map(|(k, _)| k);
            if let Some(k) = oldest {
                self.cells.remove(&k);
            }
        }
    }

    /// How a multiplex does here, 0 (always gone) .. 1 (always played): this
    /// cell, else the 8 around it together. None: nothing noted.
    pub fn rating(&self, pos: Option<(f64, f64)>, mux: &(String, u16)) -> Option<f32> {
        let (a, b) = cell(pos?);
        let key = mux_key(mux);
        let get = |da: i64, db: i64| self.cells.get(&format!("{},{}", a + da, b + db)).and_then(|c| c.get(&key));
        if let Some(r) = get(0, 0).filter(|r| r.ok + r.bad >= 2) {
            return Some(r.ok as f32 / (r.ok + r.bad) as f32);
        }
        let (mut ok, mut bad) = (0, 0);
        for da in -1..=1 {
            for db in -1..=1 {
                if let Some(r) = get(da, db) {
                    ok += r.ok;
                    bad += r.bad;
                }
            }
        }
        (ok + bad >= 2).then(|| ok as f32 / (ok + bad) as f32)
    }

    /// The multiplex heard mostly fails in this cell (noted at least 3 times).
    pub fn fails_here(&self, o: &Obs) -> bool {
        let Some(p) = o.pos else { return false };
        let (a, b) = cell(p);
        self.cells
            .get(&format!("{a},{b}"))
            .and_then(|c| c.get(&mux_key(&(o.channel.clone(), o.eid.unwrap_or(0)))))
            .is_some_and(|r| r.ok + r.bad >= 3 && r.bad * 2 > r.ok + r.bad)
    }
}

/// Ranks the candidates: the memory of places first (a multiplex that played
/// here, with the SNR it had), else the predicted level of its strongest
/// transmitter (`predict`: dBm, None when the transmitter list knows none),
/// a server near here of the server map hearing it well (`heard`: its SNR in
/// dB and km), a little bonus for the multiplex the listener chose. Highest
/// score first.
pub fn rank(
    mut list: Vec<Candidate>,
    pos: Option<(f64, f64)>,
    places: &Places,
    predict: &dyn Fn(&Candidate) -> Option<(f32, String)>,
    heard: &dyn Fn(&Candidate) -> Option<(f32, u32)>,
) -> Vec<Candidate> {
    for c in &mut list {
        let mut basis = Vec::new();
        let mut score = 0.0;
        let memory = places.rating(pos, &c.mux());
        if let Some(r) = memory {
            // (it outweighs any prediction)
            score += 120.0 * r - 60.0;
            basis.push(format!("played here {:.0} % of the time", r * 100.0));
        }
        let heard = heard(c);
        let predicted = predict(c);
        match &predicted {
            Some((dbm, tx)) => {
                // (-100 dBm or so is where DAB ends)
                score += ((dbm + 100.0) / 2.0).clamp(-40.0, 40.0);
                basis.push(format!("{tx}, {dbm:.0} dBm predicted"));
            }
            None if memory.is_none() && heard.is_none() => {
                score -= 45.0;
                basis.push("no transmitter known".into());
            }
            None => {}
        }
        if let Some((snr, km)) = heard {
            // (a server sits higher and has a better antenna than a car: without a
            // transmitter known it counts like one predicted weak to fair, beside
            // one only a little)
            score += if predicted.is_some() || memory.is_some() { 3.0 } else { ((snr - 10.0) / 2.0).clamp(0.0, 10.0) };
            basis.push(format!("heard at {snr:.0} dB by a server {km} km away"));
        }
        if c.why == Why::Chosen {
            score += 5.0;
        }
        if c.why == Why::Map {
            basis.insert(0, "the server map".into());
        }
        // (a look only: after every one known to carry the station)
        if c.why == Why::Nearby {
            score -= 300.0;
            basis.insert(0, "a look nearby".into());
        }
        // (the network's own name: by its transmitter, a little after the known
        // ones as strong, before the weak ones and every other look)
        if c.why == Why::SameName {
            score -= 20.0;
            basis.insert(0, "the same name nearby".into());
        }
        // (the pass through the band: last of all, in the order given)
        if c.why == Why::Scan {
            score = -1000.0;
            basis = vec!["the quick pass through the band".into()];
        }
        c.score = score;
        c.basis = basis.join(", ");
    }
    list.sort_by(|a, b| b.score.total_cmp(&a.score));
    list
}

/// Free-space level (dBm) of a transmitter of `erp_kw` at `km` on `mhz`.
pub fn free_space_dbm(erp_kw: f32, km: f64, mhz: f64) -> f32 {
    let erp_dbm = 10.0 * ((erp_kw.max(0.001) as f64) * 1e6).log10();
    let fspl = 20.0 * km.max(0.1).log10() + 20.0 * mhz.log10() + 32.44;
    (erp_dbm - fspl) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(ch: &str, eid: u16, why: Why) -> Candidate {
        Candidate { channel: ch.into(), eid, sid: 0x1111, why, score: 0.0, basis: String::new() }
    }

    struct Sim {
        t0: Instant,
        t: Duration,
        channel: String,
        tuned_at: Duration,
        /// Channels that play (with an SNR), the rest give nothing.
        plays: Vec<(&'static str, f32)>,
        last_audio: Option<Duration>,
        pos: (f64, f64),
        /// Channels with a signal but without the station.
        lacks: Vec<&'static str>,
        /// Channels whose audio breaks up: a second of it, a second without.
        choppy: Vec<&'static str>,
    }

    impl Sim {
        fn new(ch: &str) -> Self {
            Sim {
                t0: Instant::now(),
                t: Duration::ZERO,
                channel: ch.into(),
                tuned_at: Duration::ZERO,
                plays: vec![],
                last_audio: None,
                pos: (50.0, 19.0),
                lacks: vec![],
                choppy: vec![],
            }
        }
        fn obs(&self) -> Obs {
            let tuned_for = self.t - self.tuned_at;
            let playing = self.plays.iter().any(|(c, _)| *c == self.channel);
            let lacks = self.lacks.contains(&self.channel.as_str());
            Obs {
                now: self.t0 + self.t,
                channel: self.channel.clone(),
                eid: Some(match self.channel.as_str() {
                    "5A" => 1,
                    "6A" => 2,
                    "7A" => 3,
                    _ => 9,
                }),
                sid: 0x1111,
                tuned_for,
                synced: playing || lacks,
                audio_age: self.last_audio.map(|a| self.t - a),
                snr: self.plays.iter().find(|(c, _)| *c == self.channel).map_or(0.0, |p| p.1),
                pos: Some(self.pos),
                absent: lacks,
            }
        }
        /// Runs for `secs`, the follower driving the tuner; returns the switches seen.
        fn run(&mut self, f: &mut Follower, secs: f32, list: &[Candidate]) -> Vec<String> {
            let mut tuned = vec![];
            let end = self.t + Duration::from_secs_f32(secs);
            while self.t < end {
                self.t += Duration::from_millis(200);
                // audio arrives 1.5 s after tuning on a channel that plays
                let gapped = self.choppy.contains(&self.channel.as_str()) && self.t.as_millis() % 2000 >= 1000;
                if self.plays.iter().any(|(c, _)| *c == self.channel) && self.t - self.tuned_at >= Duration::from_millis(1500) && !gapped {
                    self.last_audio = Some(self.t);
                }
                let o = self.obs();
                let step = match f.step(&o) {
                    Step::NeedList => {
                        let ranked = rank(list.to_vec(), o.pos, &f.places, &|_| None, &|_| None);
                        f.start(&o, ranked).map(Step::Tune).unwrap_or(Step::Nothing)
                    }
                    s => s,
                };
                if let Step::Tune(c) = step {
                    self.channel = c.channel.clone();
                    self.tuned_at = self.t;
                    self.last_audio = None;
                    tuned.push(c.channel);
                }
            }
            tuned
        }
    }

    #[test]
    fn audio_missed_before_the_station_was_chosen_or_heard_is_no_loss() {
        // the multiplex tuned for a minute while another station (or none) was
        // decoded: the one chosen now has had no audio yet (Android Auto in the
        // emulator went to another multiplex at once, "audio back after 25.6 s")
        let mut f = Follower::default();
        f.chose("5A", 0x1111);
        let t0 = Instant::now();
        let mut o = Obs {
            now: t0,
            channel: "5A".into(),
            eid: Some(1),
            sid: 0x1111,
            tuned_for: Duration::from_secs(60),
            synced: true,
            audio_age: None,
            snr: 20.0,
            pos: Some((50.0, 19.0)),
            absent: false,
        };
        let at = |o: &mut Obs, ms: u64| {
            o.now = t0 + Duration::from_millis(ms);
            o.tuned_for = Duration::from_secs(60) + Duration::from_millis(ms);
        };
        for ms in (0..1600).step_by(200) {
            at(&mut o, ms);
            assert_eq!(f.step(&o), Step::Nothing, "at {ms} ms");
        }
        // its audio comes and plays
        for ms in (1600..10_000).step_by(200) {
            at(&mut o, ms);
            o.audio_age = Some(Duration::from_millis(100));
            assert_eq!(f.step(&o), Step::Nothing, "at {ms} ms");
        }
        // nobody listens for ten minutes (no steps, nothing decoded), then again:
        // the audio of ten minutes ago is no loss either
        o.audio_age = Some(Duration::from_secs(600));
        for ms in (610_000..611_400).step_by(200) {
            at(&mut o, ms);
            assert_eq!(f.step(&o), Step::Nothing, "at {ms} ms");
        }
        // and a real loss after that is still one
        let mut asked = false;
        for ms in (611_400..620_000).step_by(200) {
            at(&mut o, ms);
            o.audio_age = Some(Duration::from_millis(ms - 610_000));
            asked |= f.step(&o) == Step::NeedList;
        }
        assert!(asked);
    }

    #[test]
    fn a_lost_multiplex_is_left_for_one_that_plays() {
        let mut f = Follower::default();
        let mut s = Sim::new("5A");
        f.chose("5A", 0x1111);
        s.plays = vec![("5A", 20.0), ("7A", 15.0)];
        let list = [cand("5A", 1, Why::Chosen), cand("6A", 2, Why::SameSid), cand("7A", 3, Why::SameSid)];
        assert!(s.run(&mut f, 10.0, &list).is_empty());
        // 5A goes: 6A (nothing there) is tried, then 7A, which plays
        s.plays = vec![("7A", 15.0)];
        let tuned = s.run(&mut f, 20.0, &list);
        assert_eq!(tuned, vec!["6A", "7A"]);
        assert_eq!(s.channel, "7A");
        assert!(!f.searching());
        let sw = f.switches.last().unwrap();
        assert_eq!((sw.from.as_str(), sw.to.as_str()), ("5A", "7A"));
        // the audio was gone for the loss time, the failed try and the tuning
        let gap = sw.gap_s.unwrap();
        assert!(gap > 5.0 && gap < 9.0, "{gap}");
    }

    #[test]
    fn nothing_known_plays_so_a_multiplex_nearby_gets_a_look() {
        // on the road: the station list knows the station only on 5A and 6A
        // (both gone here); 8A and 9A have transmitters near, 8A without the
        // station (left as soon as its list shows it), 9A with it
        let mut f = Follower::default();
        let mut s = Sim::new("5A");
        f.chose("5A", 0x1111);
        s.plays = vec![("5A", 20.0)];
        let list = [cand("5A", 1, Why::Chosen), cand("6A", 2, Why::SameSid), cand("8A", 8, Why::Nearby), cand("9A", 9, Why::Nearby)];
        s.run(&mut f, 10.0, &list);
        s.plays = vec![("9A", 17.0)];
        s.lacks = vec!["8A"];
        let tuned = s.run(&mut f, 30.0, &list);
        assert_eq!(tuned, vec!["6A", "8A", "9A"]);
        assert_eq!(s.channel, "9A");
        let sw = f.switches.last().unwrap();
        assert_eq!((sw.from.as_str(), sw.to.as_str(), sw.why), ("5A", "9A", Why::Nearby));
        // the loss, 6A's sync time, 8A's look, 9A's audio: not 8A's TRY_AUDIO
        let gap = sw.gap_s.unwrap();
        assert!(gap < 9.5, "{gap}");
        // 8A carries nothing to mark: the memory of places is not told it failed here
        assert!(f.places.rating(Some(s.pos), &("8A".into(), 8)).is_none());
    }

    #[test]
    fn with_nothing_known_a_quick_pass_through_the_band_finds_the_station() {
        let mut f = Follower::default();
        let mut s = Sim::new("5A");
        f.chose("5A", 0x1111);
        s.plays = vec![("5A", 20.0)];
        let list = [cand("5A", 1, Why::Chosen), cand("6A", 0, Why::Scan), cand("7A", 0, Why::Scan), cand("8A", 0, Why::Scan)];
        s.run(&mut f, 10.0, &list);
        s.plays = vec![("8A", 15.0)];
        let tuned = s.run(&mut f, 20.0, &list);
        assert_eq!(tuned, vec!["6A", "7A", "8A"]);
        let sw = f.switches.last().unwrap();
        assert_eq!((sw.to.as_str(), sw.why), ("8A", Why::Scan));
        // the loss, a first round of the known ones, the pause, two empty
        // channels of SCAN_SYNC, the audio of 8A
        let gap = sw.gap_s.unwrap();
        assert!(gap < 12.5, "{gap}");
    }

    #[test]
    fn the_quick_pass_waits_its_time_at_one_place() {
        let mut f = Follower::default();
        let mut s = Sim::new("5A");
        f.chose("5A", 0x1111);
        s.plays = vec![("5A", 20.0)];
        let list = [cand("5A", 1, Why::Chosen), cand("6A", 0, Why::Scan), cand("7A", 0, Why::Scan)];
        s.run(&mut f, 10.0, &list);
        s.plays = vec![];
        // nothing anywhere: one pass in SWEEP_EVERY, the rounds between without it
        let tuned = s.run(&mut f, SWEEP_EVERY.as_secs_f32() - 5.0, &list);
        assert_eq!(tuned.iter().filter(|c| *c == "6A").count(), 1, "{tuned:?}");
        let tuned = s.run(&mut f, 60.0, &list);
        assert_eq!(tuned.iter().filter(|c| *c == "6A").count(), 1, "{tuned:?}");
        // moved on: at once again
        s.pos = (50.1, 19.0);
        let tuned = s.run(&mut f, 45.0, &list);
        assert!(tuned.iter().any(|c| c == "6A"), "{tuned:?}");
    }

    #[test]
    fn audio_that_breaks_up_without_stopping_looks_for_a_better_multiplex() {
        // a second of audio, a second without: never LOSS in a row, still bad
        let mut f = Follower::default();
        let mut s = Sim::new("5A");
        f.chose("5A", 0x1111);
        s.plays = vec![("5A", 20.0)];
        let list = [cand("5A", 1, Why::Chosen), cand("7A", 3, Why::Nearby)];
        s.run(&mut f, 10.0, &list);
        s.plays = vec![("5A", 8.0), ("7A", 18.0)];
        s.choppy = vec!["5A"];
        let tuned = s.run(&mut f, 40.0, &list);
        assert_eq!(tuned, vec!["7A"]);
        assert_eq!(s.channel, "7A");
        // and it stays there
        assert!(s.run(&mut f, 60.0, &list).is_empty());
    }

    #[test]
    fn audio_breaking_up_with_nothing_better_is_left_alone_for_a_while() {
        let mut f = Follower::default();
        let mut s = Sim::new("5A");
        f.chose("5A", 0x1111);
        s.plays = vec![("5A", 20.0)];
        let list = [cand("5A", 1, Why::Chosen), cand("7A", 3, Why::SameSid)];
        s.run(&mut f, 10.0, &list);
        // 7A has nothing here: one look, back on 5A, then a minute's rest, longer after
        s.plays = vec![("5A", 8.0)];
        s.choppy = vec!["5A"];
        let tuned = s.run(&mut f, 75.0, &list);
        assert_eq!(tuned, vec!["7A", "5A"], "{tuned:?}");
        assert_eq!(s.channel, "5A");
        let tuned = s.run(&mut f, 120.0, &list);
        assert!(tuned.len() <= 2, "{tuned:?}");
        assert!(f.switches.iter().all(|w| w.from != w.to));
    }

    #[test]
    fn a_weak_signal_that_still_plays_moves_to_a_much_better_multiplex() {
        // 11B at 2 to 4 dB plays with a dropout now and then; 11A nearby at 15 dB
        let mut f = Follower::default();
        let mut s = Sim::new("5A");
        f.chose("5A", 0x1111);
        s.plays = vec![("5A", 4.0), ("9A", 15.0)];
        let list = [cand("5A", 1, Why::Chosen), cand("9A", 9, Why::Nearby)];
        let tuned = s.run(&mut f, 40.0, &list);
        assert_eq!(tuned, vec!["9A"]);
        assert!(s.run(&mut f, 60.0, &list).is_empty());
    }

    #[test]
    fn a_weak_signal_stays_when_the_other_one_is_not_better() {
        let mut f = Follower::default();
        let mut s = Sim::new("5A");
        f.chose("5A", 0x1111);
        s.plays = vec![("5A", 4.0), ("9A", 5.0)];
        let list = [cand("5A", 1, Why::Chosen), cand("9A", 9, Why::SameSid)];
        let tuned = s.run(&mut f, 50.0, &list);
        assert_eq!(tuned, vec!["9A", "5A"], "{tuned:?}");
        // a minute's rest, then two, ...: few looks
        let tuned = s.run(&mut f, 120.0, &list);
        assert!(tuned.len() <= 2, "{tuned:?}");
        assert!(f.switches.is_empty());
    }

    #[test]
    fn a_multiplex_of_the_same_name_nearby_comes_before_weak_known_ones_and_other_looks() {
        let places = Places::default();
        let list = vec![cand("12C", 5, Why::Nearby), cand("8B", 2, Why::SameSid), cand("11A", 9, Why::SameName)];
        let predict = |c: &Candidate| match c.channel.as_str() {
            "11A" => Some((-55.0, "Skrzyczne 18 km".to_string())),
            "12C" => Some((-40.0, "near".to_string())),
            _ => None,
        };
        let r = rank(list, Some((50.0, 19.0)), &places, &predict, &|_| None);
        assert_eq!(r.iter().map(|c| c.channel.as_str()).collect::<Vec<_>>(), vec!["11A", "8B", "12C"]);
    }

    #[test]
    fn a_look_nearby_comes_after_every_multiplex_known_to_carry_it() {
        let places = Places::default();
        let list = vec![cand("9A", 9, Why::Nearby), cand("6A", 2, Why::SameSid)];
        let predict = |c: &Candidate| match c.channel.as_str() {
            "9A" => Some((-50.0, "near".to_string())),
            _ => Some((-98.0, "far".to_string())),
        };
        let r = rank(list, Some((50.0, 19.0)), &places, &predict, &|_| None);
        assert_eq!(r.iter().map(|c| c.channel.as_str()).collect::<Vec<_>>(), vec!["6A", "9A"]);
    }

    #[test]
    fn without_any_signal_the_tuner_does_not_hop_all_the_time() {
        let mut f = Follower::default();
        let mut s = Sim::new("5A");
        f.chose("5A", 0x1111);
        s.plays = vec![("5A", 20.0)];
        let list = [cand("5A", 1, Why::Chosen), cand("6A", 2, Why::SameSid), cand("7A", 3, Why::SameSid)];
        s.run(&mut f, 10.0, &list);
        s.plays = vec![];
        let tuned = s.run(&mut f, 180.0, &list);
        // rounds with growing pauses: far fewer tunings than one per try time
        assert!(tuned.len() < 30, "{} tunings: {tuned:?}", tuned.len());
        assert!(f.searching());
        // the signal comes back on the chosen one: found in the next round
        s.plays = vec![("5A", 18.0)];
        s.run(&mut f, 60.0, &list);
        assert!(!f.searching());
        assert_eq!(s.channel, "5A");
    }

    #[test]
    fn the_memory_of_places_plans_a_switch_before_the_audio_goes() {
        let mut f = Follower::default();
        let mut s = Sim::new("5A");
        f.chose("5A", 0x1111);
        let list = [cand("5A", 1, Why::Chosen), cand("7A", 3, Why::SameSid)];
        // earlier drives: here 5A was gone, 7A played
        for _ in 0..4 {
            f.places.note(Some(s.pos), &("5A".into(), 1), false, 0.0);
            f.places.note(Some(s.pos), &("7A".into(), 3), true, 18.0);
        }
        s.plays = vec![("5A", 6.0), ("7A", 18.0)];
        let tuned = s.run(&mut f, 70.0, &list);
        assert_eq!(tuned, vec!["7A"]);
        assert!(f.switches.last().unwrap().planned);
    }

    #[test]
    fn ranking_goes_by_the_memory_then_the_transmitters() {
        let mut places = Places::default();
        let pos = Some((50.0, 19.0));
        for _ in 0..3 {
            places.note(pos, &("7A".into(), 3), true, 12.0);
        }
        let list = vec![cand("5A", 1, Why::Chosen), cand("6A", 2, Why::SameSid), cand("7A", 3, Why::SameSid)];
        let predict = |c: &Candidate| match c.channel.as_str() {
            "5A" => Some((-95.0, "far".to_string())),
            "6A" => Some((-70.0, "near".to_string())),
            _ => None,
        };
        let r = rank(list, pos, &places, &predict, &|_| None);
        let order: Vec<&str> = r.iter().map(|c| c.channel.as_str()).collect();
        assert_eq!(order, vec!["7A", "6A", "5A"]);
    }

    #[test]
    fn a_multiplex_a_server_near_hears_well_comes_before_unknown_ones() {
        let places = Places::default();
        let list = vec![cand("5C", 1, Why::SameSid), cand("11C", 2, Why::Map), cand("11A", 3, Why::Map), cand("12A", 4, Why::Map)];
        let predict = |c: &Candidate| match c.channel.as_str() {
            "11A" => Some((-60.0, "Skrzyczne 14 km".to_string())),
            "11C" => Some((-88.0, "Opole 100 km".to_string())),
            _ => None,
        };
        let heard = |c: &Candidate| match c.channel.as_str() {
            "11A" | "11C" => Some((23.0, 6)),
            "12A" => Some((25.0, 12)),
            _ => None,
        };
        let r = rank(list, Some((49.8, 19.1)), &places, &predict, &heard);
        assert_eq!(r.iter().map(|c| c.channel.as_str()).collect::<Vec<_>>(), vec!["11A", "11C", "12A", "5C"]);
        assert!(r[2].basis.contains("heard at 25 dB by a server 12 km away"), "{}", r[2].basis);
        assert!(r[2].score > 0.0 && r[3].score < -40.0);
    }

    #[test]
    fn free_space_levels() {
        // 10 kW at 50 km on 220 MHz: about -43 dBm
        let l = free_space_dbm(10.0, 50.0, 220.0);
        assert!((l + 43.3).abs() < 0.5, "{l}");
        assert!(free_space_dbm(10.0, 100.0, 220.0) < l - 5.9);
    }
}
