//! The radio's side of following the station heard to another multiplex
//! (muxfollow.rs): when it runs, what it observes, the candidates with their
//! ranking, the tuning, and the memory of places on the disk.

use super::Radio;
use crate::hub::text;
use crate::muxfollow::{self, Candidate, Obs, Places, Step, Why};
use magicdab_dab::consts::{canonical_channel, channel_frequency, channel_name, is_cable};
use magicdab_dab::receiver::ServiceKey;
use magicdab_sdr::DeviceConfig;
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

/// The follower is asked at most this often.
const STEP_EVERY: Duration = Duration::from_millis(200);
/// The memory of places is written at most this often (and at the end).
const SAVE_EVERY: Duration = Duration::from_secs(300);
/// Multiplexes not known to carry the station get a look when a transmitter
/// of theirs is this near, at most this many (the strongest predicted).
const NEARBY_KM: f64 = 60.0;
const NEARBY_MAX: usize = 3;
/// The quick pass through the band takes first the channels with a
/// transmitter this near (the strongest predicted first).
const SWEEP_TX_KM: f64 = 150.0;

pub(super) fn places_path(dir: &Path) -> std::path::PathBuf {
    dir.join("places.json")
}

pub(super) fn load_places(dir: &Path) -> Places {
    std::fs::read_to_string(places_path(dir)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

impl Radio {
    /// Following runs: switched on, a tuner (not a recording, a stream or the
    /// DTR-100's own tuning), no scan, no channel fixed or locked by the admin,
    /// and someone listening to the station on the main receiver.
    fn follow_on(&self) -> Option<ServiceKey> {
        if !self.settings.mux_follow || self.scan.is_some() || self.fixed_channel.is_some() || self.settings.tuner_locked {
            return None;
        }
        if matches!(self.settings.device, DeviceConfig::None | DeviceConfig::RawFile { .. } | DeviceConfig::Dtr100) {
            return None;
        }
        // (no tuner plugged in, or it fails: nothing to look for, "searching" would be wrong)
        if !self.device_running {
            return None;
        }
        let key = self.main_service?;
        let heard = self.wants.get(&key).is_some_and(|w| w.0 || w.1)
            || self.speaker_on == Some((0, key))
            || self.app_play
            || self.streams_wanted.contains(&key.sid);
        heard.then_some(key)
    }

    pub(super) fn step_follow(&mut self) {
        if self.follow_stepped.elapsed() < STEP_EVERY {
            return;
        }
        self.follow_stepped = Instant::now();
        if self.mux_follow.places.dirty && (self.places_saved.elapsed() > SAVE_EVERY) {
            self.save_places();
        }
        let (Some(key), Some(channel)) = (self.follow_on(), self.channel.clone()) else {
            // (switched off, or the tuner gone: a search ends; the station is taken up
            // again as chosen once it is heard)
            if self.mux_follow.chosen().is_some() && (!self.settings.mux_follow || !self.device_running) {
                self.mux_follow.stop();
                self.follow_seen = None;
            }
            if self.mux_follow.searching() != self.follow_searching_sent {
                self.follow_searching_sent = self.mux_follow.searching();
                self.broadcast_follow();
            }
            return;
        };
        // a station chosen by the listener (or tuned by hand), not by the follower
        let now = (channel.clone(), key.sid);
        if self.follow_seen.as_ref() != Some(&now) {
            if self.follow_expect.as_ref() != Some(&now) {
                self.mux_follow.chose(&channel, key.sid);
                self.follow_ids = BTreeSet::from([key.sid]);
                self.follow_oe.clear();
            }
            self.follow_seen = Some(now);
        }
        self.learn_links();
        let o = Obs {
            now: Instant::now(),
            channel: channel.clone(),
            eid: self.ensemble.eid,
            sid: key.sid,
            tuned_for: self.tuned_at.elapsed(),
            synced: self.signal.synced,
            audio_age: self.last_audio.get(&key).map(|t| t.elapsed()),
            snr: self.signal.snr,
            pos: self.settings.location.as_ref().map(|l| (l.lat, l.lon)),
            // (the station list of the multiplex tuned lacks every SId of the station)
            absent: self.signal.synced
                && self.ensemble.eid.is_some()
                && !self.ensemble.services.is_empty()
                && !self.follow_ids.iter().any(|s| self.ensemble.services.contains_key(s)),
        };
        // the server map is asked where the station is near here (a cell of about 10 km
        // without an answer; on a thread of its own)
        if let (true, Some(pos), Some(station)) = (self.settings.follow_map, o.pos, self.follow_station(o.sid)) {
            let map =
                if self.settings.server_map.url.is_empty() { crate::servermap::DEFAULT_URL } else { self.settings.server_map.url.as_str() };
            self.follow_hints.want(map, pos, &station);
        }
        let done = self.mux_follow.switches.len();
        let step = match self.mux_follow.step(&o) {
            Step::NeedList => {
                let list = self.follow_candidates(&o);
                // (servers near here of the server map hearing them well)
                let hints = match (self.settings.follow_map, o.pos, self.follow_station(o.sid)) {
                    (true, Some(pos), Some(station)) => self.follow_hints.near(pos, &station),
                    _ => Vec::new(),
                };
                let heard =
                    |c: &Candidate| hints.iter().find(|h| h.channel == c.channel && (c.eid == 0 || h.eid == c.eid)).and_then(|h| h.heard);
                let ranked = muxfollow::rank(list, o.pos, &self.mux_follow.places, &|c| self.predict_level(c, o.pos), &heard);
                log::debug!(
                    "follow: candidates {}",
                    ranked
                        .iter()
                        .map(|c| format!("{} {:04X}/{:X} {:.0} ({})", c.channel, c.eid, c.sid, c.score, c.basis))
                        .collect::<Vec<_>>()
                        .join("; ")
                );
                self.mux_follow.start(&o, ranked).map(Step::Tune).unwrap_or(Step::Nothing)
            }
            s => s,
        };
        if let Step::Tune(c) = step {
            self.follow_to(&c);
        }
        // a switch that plays: the pages say where to
        if self.mux_follow.switches.len() != done {
            if let Some(s) = self.mux_follow.switches.last() {
                let label = self.ensemble.label.as_ref().map(|l| l.text.trim().to_string()).unwrap_or_default();
                self.hub.broadcast_main(text(&json!({"type": "notice", "level": "info", "message": format!("follow:{}:{}", s.to, label)})));
            }
            self.broadcast_follow();
        }
        if self.mux_follow.searching() != self.follow_searching_sent {
            self.follow_searching_sent = self.mux_follow.searching();
            self.broadcast_follow();
        }
    }

    /// The SIds of the station followed: the one chosen, and those hard-linked
    /// to it by FIG 0/6 of the multiplexes heard since (active sets); and what
    /// FIG 0/24 and FIG 0/21 of every multiplex heard said of other ensembles
    /// carrying them, and where those are (kept: on another multiplex, one
    /// that does not tell, they are still known).
    fn learn_links(&mut self) {
        for oe in &self.ensemble.oe_services {
            if self.follow_ids.contains(&oe.sid) {
                let e = self.follow_oe.entry(oe.sid).or_default();
                for &eid in &oe.eids {
                    e.insert(eid);
                }
            }
        }
        for fi in &self.ensemble.frequency_info {
            if fi.rm == 0 {
                if let Ok(eid) = u16::try_from(fi.id) {
                    let chs = self.follow_fi.entry(eid).or_default();
                    for f in &fi.frequencies {
                        if let Some(ch) = channel_name(f.khz) {
                            chs.insert(ch.to_string());
                        }
                    }
                }
            }
        }
        for set in &self.ensemble.linkage {
            if !set.hard || !set.active {
                continue;
            }
            let ids: Vec<u32> = set.ids.iter().filter(|i| i.kind == 0).map(|i| i.id).chain(set.key_sid).collect();
            if ids.iter().any(|i| self.follow_ids.contains(i)) {
                for i in ids {
                    if self.follow_ids.insert(i) {
                        log::info!("follow: {:X} is hard-linked to the station followed (FIG 0/6)", i);
                    }
                }
            }
        }
    }

    /// The multiplexes carrying the station followed: the station list of
    /// earlier scans, FIG 0/24 of the multiplex heard (with FIG 0/21, the list
    /// or the transmitter list for its channel), and the one the listener chose.
    fn follow_candidates(&self, o: &Obs) -> Vec<Candidate> {
        let chosen = self.mux_follow.chosen().cloned();
        let ids = &self.follow_ids;
        let mut out: Vec<Candidate> = Vec::new();
        let mut add = |c: Candidate| {
            // (a cable channel while they are off, a virtual one without a stream)
            if !self.settings.has_channel(&c.channel) {
                return;
            }
            if let Some(e) = out.iter_mut().find(|x| x.channel == c.channel) {
                // (the list knows the EId better than a guess)
                if e.eid == 0 {
                    e.eid = c.eid;
                }
                return;
            }
            out.push(c);
        };
        let why_of = |channel: &str, sid: u32| {
            if chosen.as_ref().is_some_and(|(c, s)| c == channel && *s == sid) {
                Why::Chosen
            } else if chosen.as_ref().is_some_and(|(_, s)| *s == sid) {
                Why::SameSid
            } else {
                Why::HardLink
            }
        };
        // the multiplex heard, the station on it
        add(Candidate {
            channel: o.channel.clone(),
            eid: o.eid.unwrap_or(0),
            sid: o.sid,
            why: why_of(&o.channel, o.sid),
            score: 0.0,
            basis: String::new(),
        });
        for e in &self.service_list.ensembles {
            for s in &e.services {
                if ids.contains(&s.sid) && s.scids == 0 {
                    add(Candidate {
                        channel: e.channel.clone(),
                        eid: e.eid,
                        sid: s.sid,
                        why: why_of(&e.channel, s.sid),
                        score: 0.0,
                        basis: String::new(),
                    });
                }
            }
        }
        // other ensembles with the station (FIG 0/24 of the multiplexes heard), where they are
        for (&sid, eids) in &self.follow_oe {
            if !ids.contains(&sid) {
                continue;
            }
            for &eid in eids {
                for ch in self.channels_of(eid) {
                    add(Candidate { channel: ch, eid, sid, why: Why::OtherEnsemble, score: 0.0, basis: String::new() });
                }
            }
        }
        // where the server map has the station, near here (an answer of before, also offline)
        if let (true, Some(pos), Some(station)) = (self.settings.follow_map, o.pos, self.follow_station(o.sid)) {
            for h in self.follow_hints.near(pos, &station) {
                add(Candidate { channel: h.channel, eid: h.eid, sid: o.sid, why: Why::Map, score: 0.0, basis: String::new() });
            }
        }
        if let Some((ch, sid)) = chosen {
            let eid = self.service_list.ensembles.iter().find(|e| e.channel == ch).map_or(0, |e| e.eid);
            add(Candidate { channel: ch, eid, sid, why: Why::Chosen, score: 0.0, basis: String::new() });
        }
        let near = self.nearby(o, &out);
        out.extend(near);
        let sweep = self.sweep_channels(o, &out);
        out.extend(sweep);
        out
    }

    /// Every channel not among the candidates, for the quick pass through the
    /// band (muxfollow: Why::Scan; the follower takes them at most once in a
    /// while): those with a transmitter strong here first (the transmitter
    /// list, any multiplex), the rest in the band's order.
    fn sweep_channels(&self, o: &Obs, known: &[Candidate]) -> Vec<Candidate> {
        let near = o.pos.map(|(lat, lon)| ((lat, lon), self.txdb.within(lat, lon, SWEEP_TX_KM)));
        let level = |ch: &str, khz: u32| -> f32 {
            let Some((pos, txs)) = &near else { return f32::MIN };
            txs.iter()
                .filter(|t| canonical_channel(&t.channel) == Some(ch))
                .map(|t| muxfollow::free_space_dbm(t.power_kw.max(0.01), muxfollow::km(*pos, (t.lat, t.lon)), khz as f64 / 1000.0))
                .fold(f32::MIN, f32::max)
        };
        let mut chans: Vec<(f32, &'static str)> = magicdab_dab::consts::channels(self.settings.cable_channels)
            .into_iter()
            .filter(|(ch, _)| !known.iter().any(|c| c.channel == *ch))
            .map(|(ch, khz)| (level(ch, khz), ch))
            .collect();
        // (stable: the band's order where nothing is known)
        chans.sort_by(|a, b| b.0.total_cmp(&a.0));
        chans
            .into_iter()
            .map(|(_, ch)| Candidate { channel: ch.to_string(), eid: 0, sid: o.sid, why: Why::Scan, score: 0.0, basis: String::new() })
            .collect()
    }

    /// Multiplexes not known to carry the station, with a transmitter within
    /// NEARBY_KM (the transmitter list) in the station's country: every one of
    /// the same name as a multiplex that carries it (Why::SameName), and the
    /// strongest predicted NEARBY_MAX others; not those the station list knows
    /// without it. A look at them comes
    /// last (muxfollow: Why::Nearby); a regional variant of a network has the
    /// national stations under the same SIds (a scan there long ago, gone from
    /// the list since, or never made).
    fn nearby(&self, o: &Obs, known: &[Candidate]) -> Vec<Candidate> {
        let Some((lat, lon)) = o.pos else { return Vec::new() };
        let ids = &self.follow_ids;
        // (a station goes out in its own country: the country of its SId is the
        // one of the ensemble's EId, and the ECC, where the station list tells it;
        // the strong multiplexes over the border carry other stations)
        let country = |id: u32| if id > 0xFFFF { (id >> 20) & 0xF } else { (id >> 12) & 0xF };
        let ecc = self
            .service_list
            .ensembles
            .iter()
            .find_map(|e| e.services.iter().find(|s| s.sid == o.sid).map(|s| s.ecc.unwrap_or(e.ecc)))
            .filter(|&e| e != 0);
        // (the names of the multiplexes carrying the station: one of the same name,
        // or of the same network word ("DABCOM Krakow", "RB/DABCOM"), nearby is
        // the network's next region, the first to look at; on the map's station
        // lists 10.12 a station on one Polish multiplex was on another one of
        // the same name in 78 % of the cases, of the same network word in 96 %)
        let mut names: std::collections::HashSet<String> = self
            .service_list
            .ensembles
            .iter()
            .filter(|e| e.services.iter().any(|s| ids.contains(&s.sid)))
            .flat_map(|e| name_keys(&e.label))
            .collect();
        if self.ensemble.services.keys().any(|s| ids.contains(s)) {
            names.extend(self.ensemble.label.as_ref().into_iter().flat_map(|l| name_keys(&l.text)));
        }
        let mut best: Vec<(f32, Candidate)> = Vec::new();
        for t in self.txdb.within(lat, lon, NEARBY_KM) {
            if country(t.eid as u32) != country(o.sid) || ecc.is_some_and(|e| t.ecc != 0 && t.ecc != e) {
                continue;
            }
            let Some(ch) = canonical_channel(&t.channel) else { continue };
            if known.iter().any(|c| c.channel == ch) || (!self.settings.cable_channels && is_cable(ch)) {
                continue;
            }
            // (scanned, and the station is not on it)
            let lacks = |e: &crate::servicelist::EnsembleEntry| {
                e.channel == ch && e.eid == t.eid && !e.services.iter().any(|s| ids.contains(&s.sid))
            };
            if self.service_list.ensembles.iter().any(lacks) {
                continue;
            }
            let Some(khz) = channel_frequency(ch) else { continue };
            let dbm = muxfollow::free_space_dbm(t.power_kw.max(0.01), muxfollow::km((lat, lon), (t.lat, t.lon)), khz as f64 / 1000.0);
            let why = if name_keys(&t.label).iter().any(|k| names.contains(k)) { Why::SameName } else { Why::Nearby };
            match best.iter_mut().find(|(_, c)| c.channel == ch && c.eid == t.eid) {
                Some(b) => {
                    b.0 = b.0.max(dbm);
                    if why == Why::SameName {
                        b.1.why = why;
                    }
                }
                None => {
                    best.push((dbm, Candidate { channel: ch.to_string(), eid: t.eid, sid: o.sid, why, score: 0.0, basis: String::new() }))
                }
            }
        }
        best.sort_by(|a, b| b.0.total_cmp(&a.0));
        // (every one of the same name, and the strongest NEARBY_MAX others)
        let (same, other): (Vec<_>, Vec<_>) = best.into_iter().map(|(_, c)| c).partition(|c| c.why == Why::SameName);
        same.into_iter().chain(other.into_iter().take(NEARBY_MAX)).collect()
    }

    /// The station as the server map names it: ECC and SId ("E232A6"), the ECC
    /// from the station list or the multiplex heard; none for a data SId.
    fn follow_station(&self, sid: u32) -> Option<String> {
        if sid > 0xFFFF {
            return None;
        }
        let ecc = self
            .service_list
            .ensembles
            .iter()
            .find_map(|e| e.services.iter().find(|s| s.sid == sid).map(|s| s.ecc.unwrap_or(e.ecc)))
            .filter(|&e| e != 0)
            .or_else(|| self.ensemble.services.get(&sid).and_then(|s| s.ecc).or(self.ensemble.ecc))?;
        Some(format!("{ecc:02X}{sid:04X}"))
    }

    /// The channels of an ensemble: the station list, FIG 0/21 of the
    /// multiplex heard, the transmitter list.
    fn channels_of(&self, eid: u16) -> Vec<String> {
        let mut out: Vec<String> = self.service_list.ensembles.iter().filter(|e| e.eid == eid).map(|e| e.channel.clone()).collect();
        if out.is_empty() {
            out.extend(self.follow_fi.get(&eid).into_iter().flatten().cloned());
        }
        if out.is_empty() {
            out.extend(self.txdb.ensemble(eid).iter().filter_map(|t| canonical_channel(&t.channel)).map(str::to_string));
        }
        out.sort();
        out.dedup();
        out
    }

    /// The level of the strongest transmitter of a candidate here (free space,
    /// ERP): what the transmitter list says when the memory of places has nothing.
    fn predict_level(&self, c: &Candidate, pos: Option<(f64, f64)>) -> Option<(f32, String)> {
        let (lat, lon) = pos?;
        let mhz = channel_frequency(&c.channel)? as f64 / 1000.0;
        self.txdb
            .ensemble(c.eid)
            .into_iter()
            .filter(|t| canonical_channel(&t.channel) == Some(c.channel.as_str()))
            .map(|t| {
                let km = muxfollow::km((lat, lon), (t.lat, t.lon));
                (muxfollow::free_space_dbm(t.power_kw.max(0.01), km, mhz), format!("{} {:.0} km", t.location, km))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
    }

    /// Tunes to a candidate, the station on it for everybody on the main receiver.
    fn follow_to(&mut self, c: &Candidate) {
        let key = ServiceKey { sid: c.sid, scids: 0 };
        let other = self.channel.as_deref() != Some(c.channel.as_str());
        let at = self.settings.location.as_ref().map(|l| format!(", at {:.4}, {:.4}", l.lat, l.lon)).unwrap_or_default();
        log::info!("follow: trying {} ({:04X}) for {} ({}{at})", c.channel, c.eid, self.service_name(c.sid), c.basis);
        if other && !self.tune(&c.channel) {
            return;
        }
        self.follow_expect = Some((c.channel.clone(), c.sid));
        self.follow_seen = Some((c.channel.clone(), c.sid));
        if self.main_service != Some(key) || other {
            self.main_service = Some(key);
            for id in self.hub.ids_in(0) {
                self.hub.update(id, |cl| cl.service = Some(key));
            }
            self.hub.broadcast_main(text(&json!({"type": "select", "sid": key.sid, "scids": 0, "reason": "tuned"})));
        }
        self.update_decoding();
        self.broadcast_state();
        self.broadcast_follow();
    }

    /// The follower's state for the pages: searching or not, the last switches.
    pub(super) fn follow_json(&self) -> serde_json::Value {
        json!({
            "type": "follow",
            "on": self.settings.mux_follow,
            "searching": self.mux_follow.searching(),
            "chosen": self.mux_follow.chosen().map(|(c, s)| json!({"channel": c, "sid": s})),
            "switches": self.mux_follow.switches.iter().rev().take(10).collect::<Vec<_>>(),
        })
    }

    pub(super) fn broadcast_follow(&self) {
        self.hub.broadcast_main(text(&self.follow_json()));
    }

    pub(super) fn save_places(&mut self) {
        self.places_saved = Instant::now();
        if !self.mux_follow.places.dirty {
            return;
        }
        if let Ok(txt) = serde_json::to_string(&self.mux_follow.places) {
            let p = places_path(&self.data_dir);
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, txt).is_ok() && std::fs::rename(&tmp, &p).is_ok() {
                self.mux_follow.places.dirty = false;
            }
        }
    }
}

/// What a multiplex's name says of its network: the name itself ("polskie
/// radio"), and its network word, the first word of four letters or more
/// that is no general one ("dabcom" of "DABCOM Krakow" and of "RB/DABCOM").
fn name_keys(label: &str) -> Vec<String> {
    const GENERAL: [&str; 12] =
        ["radio", "digital", "regional", "local", "national", "mux", "multiplex", "dab", "dabplus", "the", "test", "ensemble"];
    let name = label.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    if name.is_empty() {
        return Vec::new();
    }
    let word =
        name.split(|c: char| !c.is_alphanumeric()).find(|w| w.chars().count() >= 4 && !GENERAL.contains(w)).map(|w| format!("word:{w}"));
    std::iter::once(name).chain(word).collect()
}

#[cfg(test)]
mod tests {
    use super::name_keys;

    #[test]
    fn the_network_of_a_multiplex_name() {
        assert_eq!(name_keys("Polskie  Radio"), vec!["polskie radio", "word:polskie"]);
        assert_eq!(name_keys("RB/DABCOM"), vec!["rb/dabcom", "word:dabcom"]);
        assert!(name_keys("DABCOM Krakow").contains(&"word:dabcom".to_string()));
        assert_eq!(name_keys("DAB+ Radio"), vec!["dab+ radio"]);
        assert!(name_keys(" ").is_empty());
    }
}
