//! The log of announcements (FIG 0/19) the main receiver saw switched on:
//! when one began and ended, its types, its sub-channel and station, on which
//! multiplex. The last MAX entries in memory (gone with a restart); the pages
//! get all of them when they connect and again at each change. Not while the
//! receiver scans the band: a scan only passes by.

use magicdab_dab::ensemble::Ensemble;
use magicdab_dab::tables::ANNOUNCEMENT_TYPES;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::VecDeque;

const MAX: usize = 200;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub start: i64,
    /// None: on air now.
    pub end: Option<i64>,
    pub channel: String,
    pub eid: u16,
    pub ensemble: String,
    pub cluster: u8,
    pub types: Vec<&'static str>,
    pub subch: u8,
    /// The station of the sub-channel (named as soon as its label came, or
    /// from the station list).
    pub service: Option<String>,
    /// Ended by the receiver, not by the station: it went to another channel,
    /// began a scan or lost the signal (the announcement lasted at least this).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
}

#[derive(Default)]
pub struct AnnLog {
    entries: VecDeque<Entry>,
}

impl AnnLog {
    /// What the main receiver hears now on `channel` (`ens` None: nothing, or
    /// a scan, so every open entry ends). True when the log changed.
    pub fn observe(&mut self, channel: Option<&str>, ens: Option<&Ensemble>, now: i64) -> bool {
        let mut changed = false;
        let eid = ens.and_then(|e| e.eid);
        // the open ones that are not on air any more (or not in the same way) end
        for e in self.entries.iter_mut().filter(|e| e.end.is_none()) {
            let here = channel == Some(e.channel.as_str()) && eid == Some(e.eid);
            let on = here
                && ens.is_some_and(|ens| {
                    ens.announcements.get(&e.cluster).is_some_and(|a| a.subch_id == e.subch && types_of(a.asw) == e.types)
                });
            if !on {
                e.end = Some(now);
                e.cut = !here;
                changed = true;
                continue;
            }
            // (an announcement switched on right after tuning comes before the labels)
            if let Some(ens) = ens {
                if e.service.is_none() {
                    e.service = service_of(ens, e.subch);
                    changed |= e.service.is_some();
                }
                if e.ensemble.is_empty() {
                    e.ensemble = ens.label.as_ref().map(|l| l.text.trim().to_string()).unwrap_or_default();
                    changed |= !e.ensemble.is_empty();
                }
            }
        }
        let (Some(ch), Some(ens), Some(eid)) = (channel, ens, eid) else { return changed };
        for a in ens.announcements.values() {
            let types = types_of(a.asw);
            let open = self.entries.iter().any(|e| {
                e.end.is_none() && e.channel == ch && e.eid == eid && e.cluster == a.cluster && e.subch == a.subch_id && e.types == types
            });
            if open {
                continue;
            }
            let service = service_of(ens, a.subch_id);
            self.entries.push_back(Entry {
                start: now,
                end: None,
                channel: ch.to_string(),
                eid,
                ensemble: ens.label.as_ref().map(|l| l.text.trim().to_string()).unwrap_or_default(),
                cluster: a.cluster,
                types,
                subch: a.subch_id,
                service,
                cut: false,
            });
            if self.entries.len() > MAX {
                self.entries.pop_front();
            }
            changed = true;
        }
        changed
    }

    /// Names still missing (the receiver left before the labels came) from
    /// the station list: the multiplex by channel and EId, the station by its
    /// sub-channel. True when one was filled in.
    pub fn fill_names(&mut self, list: &crate::servicelist::ServiceList) -> bool {
        let mut changed = false;
        for e in self.entries.iter_mut().filter(|e| e.service.is_none() || e.ensemble.is_empty()) {
            let Some(m) = list.ensembles.iter().find(|m| m.channel == e.channel && m.eid == e.eid) else { continue };
            if e.ensemble.is_empty() && !m.label.trim().is_empty() {
                e.ensemble = m.label.trim().to_string();
                changed = true;
            }
            if e.service.is_none() {
                let label = m.services.iter().find(|s| s.subch == Some(e.subch)).map(|s| s.label.trim().to_string());
                let label = label.or_else(|| m.data.iter().find(|d| d.subch == Some(e.subch)).map(|d| d.label.trim().to_string()));
                if let Some(l) = label.filter(|l| !l.is_empty()) {
                    e.service = Some(l);
                    changed = true;
                }
            }
        }
        changed
    }

    /// The message to the pages: the whole log, the oldest first.
    pub fn json(&self) -> Value {
        json!({"type": "annLog", "entries": self.entries})
    }
}

/// The station of sub-channel `subch`, once its label came.
fn service_of(ens: &Ensemble, subch: u8) -> Option<String> {
    ens.component_for_subchannel(subch).and_then(|(s, _)| s.label.as_ref()).map(|l| l.text.trim().to_string()).filter(|l| !l.is_empty())
}

/// The types of an announcement switching flag field (ASw), as view.rs names them.
fn types_of(asw: u16) -> Vec<&'static str> {
    (0..11).filter(|b| asw & (1 << b) != 0).map(|b| ANNOUNCEMENT_TYPES[b as usize]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use magicdab_dab::ensemble::AnnouncementSwitch;

    fn ens(anns: &[(u8, u16, u8)]) -> Ensemble {
        let mut e = Ensemble { eid: Some(0x1001), ..Default::default() };
        for &(cluster, asw, subch_id) in anns {
            e.announcements.insert(cluster, AnnouncementSwitch { cluster, asw, new_flag: true, subch_id, region: None });
        }
        e
    }

    #[test]
    fn an_announcement_begins_and_ends() {
        let mut log = AnnLog::default();
        assert!(!log.observe(Some("5A"), Some(&ens(&[])), 100));
        // a traffic announcement on sub-channel 3: one open entry, once
        assert!(log.observe(Some("5A"), Some(&ens(&[(1, 0b10, 3)])), 110));
        assert!(!log.observe(Some("5A"), Some(&ens(&[(1, 0b10, 3)])), 120));
        assert_eq!((log.entries.len(), log.entries[0].types.clone(), log.entries[0].end), (1, vec![ANNOUNCEMENT_TYPES[1]], None));
        // over: it ends; another one on the same cluster is a new entry
        assert!(log.observe(Some("5A"), Some(&ens(&[])), 150));
        assert_eq!(log.entries[0].end, Some(150));
        assert!(log.observe(Some("5A"), Some(&ens(&[(1, 0b1, 4)])), 160));
        assert_eq!(log.entries.len(), 2);
        // a scan or another channel ends what was open
        assert!(log.observe(Some("5A"), None, 170));
        assert_eq!(log.entries[1].end, Some(170));
        assert!(!log.observe(Some("5A"), None, 180));
    }

    /// Switched on right after tuning, before the labels: named when they
    /// come; the receiver leaving cuts it (at least that long), the station
    /// ending it does not; names still missing come from the station list.
    #[test]
    fn names_come_later_and_a_retune_cuts_it() {
        use magicdab_dab::ensemble::{Component, Label, Service};
        let mut log = AnnLog::default();
        assert!(log.observe(Some("12D"), Some(&ens(&[(1, 0b10, 10)])), 100));
        assert_eq!((log.entries[0].service.clone(), log.entries[0].ensemble.clone()), (None, String::new()));
        let mut named = ens(&[(1, 0b10, 10)]);
        named.label = Some(Label { text: "MUX D ".into(), short: String::new() });
        let component = Component {
            tmid: 0,
            ctype: 63,
            subch_id: Some(10),
            scid: None,
            scids: Some(0),
            primary: true,
            ca: false,
            label: None,
            language: None,
            user_apps: Vec::new(),
            packet_address: None,
            dg_flag: false,
        };
        named.services.insert(
            0x2F1A,
            Service {
                sid: 0x2F1A,
                label: Some(Label { text: "Station Ten".into(), short: String::new() }),
                components: vec![component],
                ..Default::default()
            },
        );
        assert!(log.observe(Some("12D"), Some(&named), 101));
        assert_eq!((log.entries[0].service.as_deref(), log.entries[0].ensemble.as_str()), (Some("Station Ten"), "MUX D"));
        // another channel: cut, at least 3 s
        assert!(log.observe(Some("12C"), Some(&ens(&[])), 103));
        assert_eq!((log.entries[0].end, log.entries[0].cut), (Some(103), true));
        // the station ends it: not cut
        log.observe(Some("12C"), Some(&ens(&[(2, 0b1, 4)])), 110);
        log.observe(Some("12C"), Some(&ens(&[])), 120);
        assert_eq!((log.entries[1].end, log.entries[1].cut), (Some(120), false));
        // left before the labels: from the station list
        log.observe(Some("5A"), Some(&ens(&[(3, 0b10, 6)])), 130);
        log.observe(None, None, 132);
        let list: crate::servicelist::ServiceList = serde_json::from_value(json!({"ensembles": [{
            "channel": "5A", "frequency": 0, "eid": 0x1001, "ecc": 0xE1, "label": "MUX A", "short": "", "lastSeen": 0,
            "services": [{"sid": 0xC5A7, "scids": 0, "label": "Station Six", "short": "", "pty": null, "codec": "DAB+", "bitrate": 96, "ecc": null, "subch": 6}]
        }]}))
        .unwrap();
        assert!(log.fill_names(&list));
        assert_eq!(
            (log.entries[2].service.as_deref(), log.entries[2].ensemble.as_str(), log.entries[2].cut),
            (Some("Station Six"), "MUX A", true)
        );
        assert!(!log.fill_names(&list));
    }

    #[test]
    fn the_log_keeps_the_last_ones() {
        let mut log = AnnLog::default();
        for i in 0..(MAX as i64 + 5) {
            log.observe(Some("5A"), Some(&ens(&[(1, 0b10, 3)])), i * 2);
            log.observe(Some("5A"), Some(&ens(&[])), i * 2 + 1);
        }
        assert_eq!(log.entries.len(), MAX);
        assert_eq!(log.entries[0].start, 10);
    }
}
