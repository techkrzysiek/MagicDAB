//! Persistent list of received ensembles and services (band scan results).

use magicdab_dab::audio::AudioFormat;
use magicdab_dab::consts::channel_order;
use magicdab_dab::ensemble::{Ensemble, Service};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEntry {
    pub sid: u32,
    pub scids: u8,
    pub label: String,
    pub short: String,
    pub pty: Option<u8>,
    pub codec: String,
    pub bitrate: u16,
    pub ecc: Option<u8>,
    /// E.g. "EEP 3-A"; empty when unknown.
    #[serde(default)]
    pub protection: String,
    /// FIG 0/5 language code.
    #[serde(default)]
    pub language: Option<u8>,
    /// Sub-channel of its audio.
    #[serde(default)]
    pub subch: Option<u8>,
    /// Conditional access (scrambled).
    #[serde(default)]
    pub ca: bool,
    /// User applications of its components (FIG 0/13: 2 slideshow, 7 SPI...).
    #[serde(default)]
    pub apps: Vec<u16>,
    /// Its audio as the decoder found it; unknown until it was played.
    #[serde(default)]
    pub format: Option<FormatEntry>,
}

/// A sub-channel (FIG 0/1): its place among the 864 capacity units.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Hash)]
#[serde(rename_all = "camelCase")]
pub struct SubchEntry {
    pub id: u8,
    pub start: u16,
    pub size: u16,
    /// E.g. "EEP 3-A"; empty when unknown.
    pub protection: String,
    pub bitrate: u16,
}

/// The audio of a service as decoded.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Hash)]
#[serde(rename_all = "camelCase")]
pub struct FormatEntry {
    /// "AAC-LC", "HE-AAC", "HE-AAC v2" or "MP2".
    pub codec: String,
    pub sample_rate: u32,
    pub stereo: bool,
}

impl FormatEntry {
    pub fn of(f: &AudioFormat) -> Self {
        FormatEntry { codec: f.codec.clone(), sample_rate: f.sample_rate, stereo: f.stereo }
    }
}

/// A secondary audio component (SCIdS 1, 2...): a programme of its own, on
/// its own sub-channel, under the SId of a service.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SecondaryEntry {
    pub sid: u32,
    pub scids: u8,
    /// Its label (FIG 1/4); empty when it has none.
    pub label: String,
    pub short: String,
    pub codec: String,
    pub bitrate: u16,
    pub subch: Option<u8>,
}

/// A data service (EPG, TPEG, Journaline...).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Hash)]
#[serde(rename_all = "camelCase")]
pub struct DataEntry {
    pub sid: u32,
    pub label: String,
    pub short: String,
    pub subch: Option<u8>,
    /// Packet address; none for a data stream.
    pub packet: Option<u16>,
    pub apps: Vec<u16>,
    pub ca: bool,
}

/// The user applications of a service's components, each once.
fn apps(s: &Service) -> Vec<u16> {
    let mut a: Vec<u16> = s.components.iter().flat_map(|c| c.user_apps.iter().map(|u| u.ua_type)).collect();
    a.sort_unstable();
    a.dedup();
    a
}

fn scrambled(s: &Service) -> bool {
    s.ca_id != 0 || s.primary().is_some_and(|c| c.ca)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnsembleEntry {
    pub channel: String,
    /// kHz; 0: a virtual channel.
    pub frequency: u32,
    pub eid: u16,
    pub ecc: u8,
    pub label: String,
    pub short: String,
    pub services: Vec<ServiceEntry>,
    /// Unix time of the last reception.
    pub last_seen: i64,
    #[serde(default)]
    pub snr: f32,
    #[serde(default)]
    pub tii: Vec<String>,
    /// When each of `tii` was last heard (Unix time): one not heard for
    /// TII_FORGET leaves (a code the decoder once made up does not stay).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tii_heard: BTreeMap<String, i64>,
    /// The sub-channels, by start.
    #[serde(default)]
    pub subchannels: Vec<SubchEntry>,
    /// Data services (`services` are the radio stations).
    #[serde(default)]
    pub data: Vec<DataEntry>,
    /// Secondary audio components of the stations (not sent to the server map).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secondary: Vec<SecondaryEntry>,
    /// Band scans that looked at its channel and did not find it since it
    /// was last received (prune_gone).
    #[serde(default)]
    pub misses: u32,
    /// Its EId came in FIBs received as they are (`Ensemble::eid_sure`), in
    /// this or an earlier reception: only such go to the server map (lists
    /// from before it was kept: yes).
    #[serde(default = "yes")]
    pub sure: bool,
}

impl EnsembleEntry {
    /// The ECC its stations and data services were stored with, when all of the
    /// country of its EId have the same: an entry whose own a weak reception
    /// took (versions up to 0.3.100).
    fn ecc_inside(&self) -> Option<u8> {
        let country = self.eid >> 12;
        let stations = self.services.iter().filter(|s| (s.sid >> 12) as u16 == country).filter_map(|s| s.ecc);
        let data = self.data.iter().filter(|d| (d.sid >> 20) as u16 & 0x0F == country).map(|d| (d.sid >> 24) as u8);
        let mut eccs = stations.chain(data).filter(|&ecc| ecc != 0);
        let ecc = eccs.next()?;
        eccs.all(|other| other == ecc).then_some(ecc)
    }
}

fn yes() -> bool {
    true
}

/// A multiplex not received for a day, although band scans looked for it
/// at least this many times meanwhile, leaves the list (a tropo opening is
/// over); the next scan that hears it brings it back.
pub const GONE_AFTER: i64 = 24 * 3600;
/// TII codes an entry keeps (the ones heard last).
const TII_KEPT: usize = 16;
/// A code not heard for this long leaves the entry, once the multiplex is heard.
const TII_FORGET: i64 = 30 * 86400;
pub const GONE_MISSES: u32 = 10;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ServiceList {
    pub ensembles: Vec<EnsembleEntry>,
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl ServiceList {
    /// Whether one SId and ECC is given to two stations here: heard under two
    /// names not alike (KITE101! and MÖWE JAZZ, C5A7).
    /// Only then do their logos go by multiplex and name (spi.rs best_logo).
    pub fn sid_conflict(&self, sid: u32, ecc: u8) -> bool {
        let mut names: Vec<&str> = Vec::new();
        for e in &self.ensembles {
            for s in e.services.iter().filter(|s| s.sid == sid && s.ecc.unwrap_or(e.ecc) == ecc && !s.label.trim().is_empty()) {
                if names.iter().all(|n| !crate::radiodns::same_station(n, &s.label)) {
                    names.push(&s.label);
                }
            }
        }
        names.len() > 1
    }

    pub fn load(dir: &Path) -> Self {
        let mut list: Self = std::fs::read_to_string(path(dir)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        for e in list.ensembles.iter_mut().filter(|e| e.ecc == 0) {
            e.ecc = e.ecc_inside().unwrap_or(0);
        }
        list
    }

    pub fn save(&self, dir: &Path) {
        if let Ok(txt) = serde_json::to_string_pretty(self) {
            let p = path(dir);
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, txt).is_ok() {
                let _ = std::fs::rename(&tmp, p);
            }
        }
    }

    /// The ECC of the multiplex `ens` from earlier receptions on `channel`. Under
    /// another name (or none yet) it may be a multiplex of another country.
    pub fn known_ecc(&self, channel: &str, ens: &Ensemble) -> Option<u8> {
        let name = |s: &str| s.trim().to_lowercase();
        let (eid, label) = (ens.eid?, name(&ens.label.as_ref()?.text));
        let e = self.ensembles.iter().find(|e| e.channel == channel && e.eid == eid && name(&e.label) == label)?;
        Some(e.ecc).filter(|&ecc| ecc != 0)
    }

    /// The receiver hears `eid` on `channel` now: the entry's time and signal
    /// are refreshed (also while nothing else in it changes) and the TII codes
    /// decoded join its own (the oldest go beyond TII_KEPT). True when a code
    /// is new: worth saving and sending.
    pub fn heard(&mut self, channel: &str, eid: u16, snr: f32, tii: &[String]) -> bool {
        let Some(e) = self.ensembles.iter_mut().find(|e| e.channel == channel && e.eid == eid) else { return false };
        let t = now();
        e.last_seen = t;
        e.snr = snr;
        let mut added = false;
        for code in tii {
            if !e.tii.contains(code) {
                e.tii.push(code.clone());
                added = true;
            }
            e.tii_heard.insert(code.clone(), t);
        }
        // (codes kept by older versions, without a time: counted from now)
        for code in &e.tii {
            e.tii_heard.entry(code.clone()).or_insert(t);
        }
        let before = e.tii.len();
        e.tii.retain(|c| e.tii_heard.get(c).is_some_and(|&h| t - h <= TII_FORGET));
        let forgot = e.tii.len() != before;
        if e.tii.len() > TII_KEPT {
            let extra = e.tii.len() - TII_KEPT;
            e.tii.drain(..extra);
        }
        e.tii_heard.retain(|c, _| e.tii.contains(c));
        added || forgot
    }

    /// Insert or replace the entry of an ensemble received on `channel`.
    /// Returns true when the list changed.
    pub fn update(&mut self, channel: &str, frequency: u32, ens: &Ensemble, snr: f32) -> bool {
        let Some(eid) = ens.eid else { return false };
        let ecc = ens.ecc.or_else(|| self.known_ecc(channel, ens));
        let label = ens.label.as_ref().map(|l| l.text.clone()).unwrap_or_default();
        if label.is_empty() {
            return false;
        }
        let mut services: Vec<ServiceEntry> = ens
            .services
            .values()
            .filter(|s| s.is_audio() && s.label.is_some())
            .map(|s| {
                let p = s.primary();
                let sc = p.and_then(|c| c.subch_id).and_then(|id| ens.subchannels.get(&id));
                ServiceEntry {
                    sid: s.sid,
                    scids: 0,
                    label: s.label.as_ref().map(|l| l.text.clone()).unwrap_or_default(),
                    short: s.label.as_ref().map(|l| l.short.clone()).unwrap_or_default(),
                    pty: s.pty,
                    codec: if p.map(|c| c.is_dabplus()).unwrap_or(false) { "DAB+".into() } else { "DAB".into() },
                    bitrate: sc.map(|x| x.bitrate).unwrap_or(0),
                    ecc: s.ecc.or(ecc),
                    protection: sc.map(|x| x.protection_label.clone()).unwrap_or_default(),
                    language: s.language.or_else(|| p.and_then(|c| c.language)),
                    subch: p.and_then(|c| c.subch_id),
                    ca: scrambled(s),
                    apps: apps(s),
                    format: None,
                }
            })
            .collect();
        services.sort_by_key(|a| a.label.to_lowercase());
        let mut subchannels: Vec<SubchEntry> = ens
            .subchannels
            .values()
            .map(|c| SubchEntry { id: c.id, start: c.start, size: c.size, protection: c.protection_label.clone(), bitrate: c.bitrate })
            .collect();
        subchannels.sort_by_key(|c| (c.start, c.id));
        let mut data: Vec<DataEntry> = ens
            .services
            .values()
            .filter(|s| !s.is_audio() && !s.components.is_empty())
            .map(|s| {
                let p = s.primary();
                DataEntry {
                    sid: s.sid,
                    label: s.label.as_ref().map(|l| l.text.clone()).unwrap_or_default(),
                    short: s.label.as_ref().map(|l| l.short.clone()).unwrap_or_default(),
                    subch: p.and_then(|c| c.subch_id),
                    packet: p.and_then(|c| c.packet_address),
                    apps: apps(s),
                    ca: scrambled(s),
                }
            })
            .collect();
        data.sort_by_key(|d| d.sid);
        let mut secondary: Vec<SecondaryEntry> = ens
            .services
            .values()
            .filter(|s| s.is_audio() && s.label.is_some())
            .flat_map(|s| {
                s.components.iter().filter(|c| !c.primary && c.tmid == 0 && c.scids.is_some_and(|i| i > 0)).map(|c| {
                    let sc = c.subch_id.and_then(|id| ens.subchannels.get(&id));
                    SecondaryEntry {
                        sid: s.sid,
                        scids: c.scids.unwrap_or(0),
                        label: c.label.as_ref().map(|l| l.text.clone()).unwrap_or_default(),
                        short: c.label.as_ref().map(|l| l.short.clone()).unwrap_or_default(),
                        codec: if c.is_dabplus() { "DAB+".into() } else { "DAB".into() },
                        bitrate: sc.map(|x| x.bitrate).unwrap_or(0),
                        subch: c.subch_id,
                    }
                })
            })
            .collect();
        secondary.sort_by_key(|c| (c.sid, c.scids));
        let entry = EnsembleEntry {
            channel: channel.to_string(),
            frequency,
            eid,
            ecc: ecc.unwrap_or(0),
            label,
            short: ens.label.as_ref().map(|l| l.short.clone()).unwrap_or_default(),
            services,
            last_seen: now(),
            snr,
            tii: Vec::new(),
            tii_heard: BTreeMap::new(),
            subchannels,
            data,
            secondary,
            misses: 0,
            sure: ens.eid_sure,
        };
        // with a weak signal not all labels may have arrived yet: keep the
        // services known from earlier receptions until the list is complete
        let complete = ens.services.values().filter(|s| s.is_audio()).all(|s| s.label.is_some());
        let mut entry = entry;
        if let Some(old) = self.ensembles.iter().find(|e| e.channel == channel && e.eid == eid) {
            entry.sure |= old.sure;
            if !complete {
                for svc in &old.services {
                    if !entry.services.iter().any(|n| n.sid == svc.sid) {
                        entry.services.push(svc.clone());
                    }
                }
                entry.services.sort_by_key(|a| a.label.to_lowercase());
                for c in &old.subchannels {
                    if !entry.subchannels.iter().any(|n| n.id == c.id) {
                        entry.subchannels.push(c.clone());
                    }
                }
                entry.subchannels.sort_by_key(|c| (c.start, c.id));
                for d in &old.data {
                    if !entry.data.iter().any(|n| n.sid == d.sid) {
                        entry.data.push(d.clone());
                    }
                }
                entry.data.sort_by_key(|d| d.sid);
                for c in &old.secondary {
                    if !entry.secondary.iter().any(|n| n.sid == c.sid && n.scids == c.scids) {
                        entry.secondary.push(c.clone());
                    }
                }
                entry.secondary.sort_by_key(|c| (c.sid, c.scids));
            }
            // a component's label (FIG 1/4) may come later than the rest
            for c in entry.secondary.iter_mut().filter(|c| c.label.is_empty()) {
                if let Some(o) = old.secondary.iter().find(|o| o.sid == c.sid && o.scids == c.scids && !o.label.is_empty()) {
                    (c.label, c.short) = (o.label.clone(), o.short.clone());
                }
            }
            // the audio of a station stays known while its sub-channel stays
            for s in entry.services.iter_mut().filter(|s| s.format.is_none()) {
                if let Some(o) =
                    old.services.iter().find(|o| o.sid == s.sid && o.codec == s.codec && o.bitrate == s.bitrate && o.subch == s.subch)
                {
                    s.format = o.format.clone();
                }
            }
        }
        // this multiplex under a former EId (same name) gives way to it
        let name = entry.label.trim().to_lowercase();
        let count = self.ensembles.len();
        // (not for an EId not sure yet: a made-up one would push the real one out)
        if entry.sure {
            self.ensembles.retain(|e| !(e.channel == channel && e.eid != eid && e.label.trim().to_lowercase() == name));
        }
        // another multiplex of this channel not heard for a day leaves it (DX:
        // muxes alternate on the air, so not at once)
        self.ensembles.retain(|e| !(e.channel == channel && e.eid != eid && e.last_seen < now() - GONE_AFTER));
        let replaced = self.ensembles.len() != count;
        match self.ensembles.iter_mut().find(|e| e.channel == channel && e.eid == eid) {
            Some(e) => {
                let changed = replaced
                    || e.ecc != entry.ecc
                    || e.services != entry.services
                    || e.label != entry.label
                    || e.short != entry.short
                    || e.subchannels != entry.subchannels
                    || e.data != entry.data
                    || e.secondary != entry.secondary
                    || e.sure != entry.sure;
                let (tii, heard) = (std::mem::take(&mut e.tii), std::mem::take(&mut e.tii_heard));
                *e = entry;
                (e.tii, e.tii_heard) = (tii, heard);
                changed
            }
            None => {
                self.ensembles.push(entry);
                self.sort();
                true
            }
        }
    }

    pub fn sort(&mut self) {
        self.ensembles.sort_by_key(|e| (channel_order(&e.channel), e.frequency, e.eid));
    }

    /// The audio of a station as decoded, kept with it. True when the list changed.
    pub fn set_format(&mut self, channel: &str, eid: u16, sid: u32, f: &FormatEntry) -> bool {
        let found = self
            .ensembles
            .iter_mut()
            .filter(|e| e.channel == channel && e.eid == eid)
            .flat_map(|e| e.services.iter_mut())
            .find(|s| s.sid == sid);
        match found {
            Some(s) if s.format.as_ref() != Some(f) => {
                s.format = Some(f.clone());
                true
            }
            _ => false,
        }
    }

    /// A band scan looked at `channel` and found the multiplexes `found`
    /// (EIds): the others of the channel missed once more.
    pub fn scanned(&mut self, channel: &str, found: &[u16]) {
        for e in self.ensembles.iter_mut().filter(|e| e.channel == channel && !found.contains(&e.eid)) {
            e.misses = e.misses.saturating_add(1);
        }
    }

    /// Takes out the multiplexes gone (GONE_AFTER, GONE_MISSES) and returns them.
    pub fn prune_gone(&mut self, now: i64) -> Vec<EnsembleEntry> {
        let (gone, keep): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.ensembles).into_iter().partition(|e| e.misses >= GONE_MISSES && now - e.last_seen > GONE_AFTER);
        self.ensembles = keep;
        gone
    }

    /// The multiplex `eid` is the only one of `channel`: a channel fed by a
    /// stream or a recording carries one multiplex, so another EId there is
    /// gone for good, not one of the muxes that alternate on the air (kept a
    /// day). True when the list changed.
    pub fn alone(&mut self, channel: &str, eid: u16) -> bool {
        let n = self.ensembles.len();
        self.ensembles.retain(|e| !(e.channel == channel && e.eid != eid));
        n != self.ensembles.len()
    }

    /// Only the multiplexes of `keep`: a channel no longer mapped to a stream
    /// had them from the stream, not from the air (and without a tuner it is
    /// never heard again, so they stayed for good). True when the list changed.
    pub fn keep_channels(&mut self, keep: &[String]) -> bool {
        let n = self.ensembles.len();
        self.ensembles.retain(|e| keep.iter().any(|c| c.eq_ignore_ascii_case(&e.channel)));
        n != self.ensembles.len()
    }

    /// Takes out the multiplexes of `channel`. True when the list changed.
    pub fn remove_channel(&mut self, channel: &str) -> bool {
        let n = self.ensembles.len();
        self.ensembles.retain(|e| !e.channel.eq_ignore_ascii_case(channel));
        n != self.ensembles.len()
    }

    pub fn remove_ensemble(&mut self, channel: &str, eid: u16) -> bool {
        let n = self.ensembles.len();
        self.ensembles.retain(|e| !(e.channel == channel && e.eid == eid));
        n != self.ensembles.len()
    }
}

fn path(dir: &Path) -> PathBuf {
    dir.join("servicelist.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An EId not sure yet (a made-up one, from FIBs added up): kept, not
    /// sure, and it does not push out the multiplex of the same name; the
    /// real one, sure once, stays sure and pushes it out.
    #[test]
    fn an_eid_not_sure_does_not_replace_the_real_one() {
        let mut l = ServiceList::default();
        let mut real = mux();
        l.update("11B", 218640, &real, 10.0);
        let mut made_up = mux();
        made_up.eid = Some(0x6F3D);
        made_up.eid_sure = false;
        l.update("11B", 218640, &made_up, 10.0);
        let sure = |l: &ServiceList| l.ensembles.iter().map(|e| (e.eid, e.sure)).collect::<Vec<_>>();
        assert_eq!(sure(&l), vec![(0x4B6E, true), (0x6F3D, false)]);
        // (the real one again, sure from before: the made-up one goes)
        real.eid_sure = false;
        l.update("11B", 218640, &real, 10.0);
        assert_eq!(sure(&l), vec![(0x4B6E, true)]);
        // (lists saved before: sure)
        let old: EnsembleEntry = serde_json::from_value(serde_json::json!({"channel": "5A", "frequency": 0, "eid": 1, "ecc": 0, "label": "A", "short": "", "services": [], "lastSeen": 0})).unwrap();
        assert!(old.sure);
    }

    /// A weak reception that caught no ECC leaves the one known, that of the
    /// stations too. Under another name it may be a multiplex of another country.
    #[test]
    fn a_reception_without_the_ecc_leaves_the_one_known() {
        let mut l = ServiceList::default();
        let eccs = |l: &ServiceList| (l.ensembles[0].ecc, l.ensembles[0].services.iter().map(|s| s.ecc).collect::<Vec<_>>());
        let weak = Ensemble { ecc: None, ..mux() };
        l.update("5A", 174928, &weak, 1.0);
        assert_eq!(eccs(&l), (0, vec![None, None]));
        // (worth saving when only the ECC is new)
        assert!(l.update("5A", 174928, &Ensemble { ecc: Some(0xE1), ..mux() }, 20.0));
        assert_eq!(eccs(&l), (0xE1, vec![Some(0xE1); 2]));
        assert!(!l.update("5A", 174928, &weak, 1.0));
        assert_eq!(eccs(&l), (0xE1, vec![Some(0xE1); 2]));
        // (what the receiver shows meanwhile: only on this channel and under this name)
        assert_eq!(l.known_ecc("5A", &weak), Some(0xE1));
        assert_eq!(l.known_ecc("5B", &weak), None);
        assert_eq!(l.known_ecc("5A", &Ensemble { label: None, ..weak.clone() }), None);
        // another one received: that one
        l.update("5A", 174928, &Ensemble { ecc: Some(0xE3), ..mux() }, 20.0);
        assert_eq!(eccs(&l), (0xE3, vec![Some(0xE3); 2]));
        let named = Ensemble { label: ens(0x4B6E, "MUX B").label, ..weak };
        l.update("5A", 174928, &named, 1.0);
        assert_eq!(eccs(&l), (0, vec![None, None]));
    }

    /// An entry that lost its ECC to a weak reception gets it back from its own
    /// stations and data services, when they agree.
    #[test]
    fn a_lost_ecc_comes_back_from_the_stations() {
        let dir = std::env::temp_dir().join(format!("magicdab-ecc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let svc = |sid: u32, ecc: Option<u8>| serde_json::json!({"sid": sid, "scids": 0, "label": "A", "short": "", "pty": null, "codec": "DAB+", "bitrate": 96, "ecc": ecc});
        let data =
            |sid: u32| serde_json::json!({"sid": sid, "label": "SPI", "short": "", "subch": 1, "packet": 1, "apps": [], "ca": false});
        let ens = |ch: &str, ecc: u8, services: Vec<serde_json::Value>, data: Vec<serde_json::Value>| serde_json::json!({"channel": ch, "frequency": 0, "eid": 0x4B6E, "ecc": ecc, "label": ch, "short": "", "services": services, "data": data, "lastSeen": 0});
        let list = serde_json::json!({"ensembles": [
            ens("5A", 0, vec![svc(0x4A11, None), svc(0x4A12, Some(0xE1))], vec![]),
            ens("5B", 0, vec![svc(0x4A11, None)], vec![data(0xE140_0001)]),
            // (a station of another country, one that differs, nothing known, one that has its own)
            ens("5C", 0, vec![svc(0x5A11, Some(0xE1))], vec![data(0xE150_0001)]),
            ens("5D", 0, vec![svc(0x4A11, Some(0xE1)), svc(0x4A12, Some(0xE2))], vec![]),
            ens("6A", 0, vec![svc(0x4A11, None)], vec![]),
            ens("6B", 0xE3, vec![svc(0x4A11, Some(0xE1))], vec![]),
        ]});
        std::fs::write(path(&dir), list.to_string()).unwrap();
        let got: Vec<u8> = ServiceList::load(&dir).ensembles.iter().map(|e| e.ecc).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got, [0xE1, 0xE1, 0, 0, 0, 0xE3]);
    }

    #[test]
    fn an_sid_given_to_two_stations_is_a_conflict() {
        let svc = |sid: u32, label: &str| serde_json::json!({"sid": sid, "scids": 0, "label": label, "short": "", "pty": null, "codec": "DAB+", "bitrate": 96, "ecc": null});
        let ens = |ch: &str, eid: u16, services: Vec<serde_json::Value>| serde_json::json!({"channel": ch, "frequency": 0, "eid": eid, "ecc": 0xE1, "label": ch, "short": "", "services": services, "lastSeen": 0});
        let list: ServiceList = serde_json::from_value(serde_json::json!({"ensembles": [
            ens("5A", 0xC7A1, vec![svc(0xC5A7, "KITE101!"), svc(0xC0E6, "Ashvale Radio")]),
            ens("9A", 0xC7B2, vec![svc(0xC5A7, "MÖWE JAZZ"), svc(0xC0E6, "ASHVALE RADIO")]),
            ens("9C", 0xC7C3, vec![svc(0xC5A7, "MÖWE JAZZ"), svc(0xC0F2, "R.KESTREL")]),
            ens("11A", 0xC7C4, vec![svc(0xC0F2, "Radio Kestrel")]),
        ]}))
        .unwrap();
        assert!(list.sid_conflict(0xC5A7, 0xE1));
        // the same station spelt otherwise is none
        assert!(!list.sid_conflict(0xC0E6, 0xE1));
        assert!(!list.sid_conflict(0xC0F2, 0xE1));
        // another ECC is another country
        assert!(!list.sid_conflict(0xC5A7, 0xE2));
    }
    use magicdab_dab::ensemble::{Component, Label, Subchannel, UserApp};
    use magicdab_dab::puncture::Protection;

    fn ens(eid: u16, label: &str) -> Ensemble {
        Ensemble { eid: Some(eid), eid_sure: true, label: Some(Label { text: label.into(), short: String::new() }), ..Default::default() }
    }

    fn subch(id: u8, start: u16, size: u16, bitrate: u16) -> Subchannel {
        Subchannel {
            id,
            start,
            size,
            protection: Protection::Eep { option: 0, level: 2 },
            bitrate,
            protection_label: "EEP 3-A".into(),
            code_rate: String::new(),
            fec_scheme: 0,
        }
    }

    fn component(tmid: u8, subch: u8, apps: &[u16], packet: Option<u16>) -> Component {
        let user_apps =
            apps.iter().map(|&ua_type| UserApp { ua_type, xpad_app_type: None, dscty: None, dg_flag: false, data: Vec::new() }).collect();
        Component {
            tmid,
            ctype: if tmid == 0 { 63 } else { 60 },
            subch_id: Some(subch),
            scid: None,
            scids: Some(0),
            primary: true,
            ca: false,
            label: None,
            language: None,
            user_apps,
            packet_address: packet,
            dg_flag: false,
        }
    }

    /// Two stations (one with a slideshow and SPI) and an EPG in packet mode.
    fn mux() -> Ensemble {
        let mut e = ens(0x4B6E, "MUX A");
        for (i, (sid, apps)) in [(0x4A91u32, &[7u16, 2][..]), (0x4A92, &[][..])].into_iter().enumerate() {
            let id = i as u8 + 1;
            e.subchannels.insert(id, subch(id, i as u16 * 72, 72, 96));
            let label = Some(Label { text: format!("Radio {i}"), short: String::new() });
            e.services.insert(sid, Service { sid, label, components: vec![component(0, id, apps, None)], ..Default::default() });
        }
        e.subchannels.insert(9, subch(9, 144, 12, 8));
        let label = Some(Label { text: "EPG".into(), short: String::new() });
        e.services.insert(
            0xE1C0_0001,
            Service { sid: 0xE1C0_0001, is_data: true, label, components: vec![component(3, 9, &[7], Some(1))], ..Default::default() },
        );
        e
    }

    #[test]
    fn multiplexes_of_virtual_channels_come_after_the_others() {
        let mut l = ServiceList::default();
        for (ch, khz) in [("N10", 0), ("13F", 239_200), ("N2", 0), ("5A", 174_928), ("17D", 264_064), ("9D", 208_064)] {
            assert!(l.update(ch, khz, &mux(), 0.0));
        }
        assert_eq!(l.ensembles.iter().map(|e| e.channel.as_str()).collect::<Vec<_>>(), ["5A", "9D", "13F", "17D", "N2", "N10"]);
    }

    #[test]
    fn tii_heard_while_tuned_joins_the_entry() {
        let mut l = ServiceList::default();
        // (the entry is written before the TII is decoded: no codes yet)
        assert!(l.update("11B", 218640, &mux(), 20.0));
        let code = |c: &str| vec![c.to_string()];
        assert!(!l.heard("11B", 0x9999, 10.0, &code("1-1")), "not in the list");
        assert!(l.heard("11B", mux().eid.unwrap(), 18.5, &code("7-1")));
        assert!(!l.heard("11B", mux().eid.unwrap(), 19.0, &code("7-1")), "known code");
        // a pass that hears no code keeps them; another update of the entry too
        assert!(!l.heard("11B", mux().eid.unwrap(), 19.0, &[]));
        l.update("11B", 218640, &mux(), 20.0);
        let e = &l.ensembles[0];
        assert_eq!((e.tii.clone(), e.snr), (code("7-1"), 20.0));
        // at most TII_KEPT, the oldest go
        let many: Vec<String> = (1..=20).map(|i| format!("1-{i}")).collect();
        assert!(l.heard("11B", mux().eid.unwrap(), 19.0, &many));
        assert_eq!((l.ensembles[0].tii.len(), l.ensembles[0].tii[0].as_str()), (TII_KEPT, "1-5"));
        assert_eq!(l.ensembles[0].tii_heard.len(), TII_KEPT);
    }

    #[test]
    fn a_code_not_heard_for_a_month_leaves() {
        let mut l = ServiceList::default();
        l.update("11B", 218640, &mux(), 20.0);
        let eid = mux().eid.unwrap();
        let codes = |c: &[&str]| c.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(l.heard("11B", eid, 19.0, &codes(&["7-1", "9-3"])));
        // (9-3 last heard a month ago)
        *l.ensembles[0].tii_heard.get_mut("9-3").unwrap() -= TII_FORGET + 1;
        assert!(l.heard("11B", eid, 19.0, &codes(&["7-1"])), "a code forgotten is a change");
        assert_eq!(l.ensembles[0].tii, codes(&["7-1"]));
        assert_eq!(l.ensembles[0].tii_heard.keys().collect::<Vec<_>>(), vec!["7-1"]);
        // a list of an older version, without times: its codes stay a month
        l.ensembles[0].tii.push("5-5".into());
        l.ensembles[0].tii_heard.clear();
        assert!(!l.heard("11B", eid, 19.0, &[]));
        assert_eq!(l.ensembles[0].tii, codes(&["7-1", "5-5"]));
    }

    #[test]
    fn the_whole_multiplex_is_kept() {
        let mut l = ServiceList::default();
        assert!(l.update("11B", 218640, &mux(), 20.0));
        let e = &l.ensembles[0];
        assert_eq!(
            e.subchannels.iter().map(|c| (c.id, c.start, c.size, c.bitrate)).collect::<Vec<_>>(),
            vec![(1, 0, 72, 96), (2, 72, 72, 96), (9, 144, 12, 8)]
        );
        assert_eq!(
            e.services.iter().map(|s| (s.sid, s.subch, s.apps.clone())).collect::<Vec<_>>(),
            vec![(0x4A91, Some(1), vec![2, 7]), (0x4A92, Some(2), vec![])]
        );
        assert_eq!(
            e.data,
            vec![DataEntry {
                sid: 0xE1C0_0001,
                label: "EPG".into(),
                short: String::new(),
                subch: Some(9),
                packet: Some(1),
                apps: vec![7],
                ca: false
            }]
        );
        // the same again (another SNR): no change
        assert!(!l.update("11B", 218640, &mux(), 18.0));
        // a reconfiguration
        let mut m = mux();
        m.subchannels.get_mut(&9).unwrap().size = 18;
        assert!(l.update("11B", 218640, &m, 18.0));
    }

    #[test]
    fn secondary_components_are_kept_and_their_label_too() {
        let mut m = mux();
        m.subchannels.insert(3, subch(3, 156, 48, 64));
        let second = Component {
            scids: Some(1),
            primary: false,
            label: Some(Label { text: "Radio 0 Chill".into(), short: "Chill".into() }),
            ..component(0, 3, &[], None)
        };
        m.services.get_mut(&0x4A91).unwrap().components.push(second.clone());
        let mut l = ServiceList::default();
        assert!(l.update("11B", 218640, &m, 20.0));
        let want = SecondaryEntry {
            sid: 0x4A91,
            scids: 1,
            label: "Radio 0 Chill".into(),
            short: "Chill".into(),
            codec: "DAB+".into(),
            bitrate: 64,
            subch: Some(3),
        };
        assert_eq!(l.ensembles[0].secondary, vec![want.clone()]);
        // (still one station each: the component is not a service of its own)
        assert_eq!(l.ensembles[0].services.len(), 2);
        // its label not received yet this time: the one from before stays
        m.services.get_mut(&0x4A91).unwrap().components[1].label = None;
        assert!(!l.update("11B", 218640, &m, 20.0));
        assert_eq!(l.ensembles[0].secondary, vec![want]);
        // off the air: gone from the list
        m.services.get_mut(&0x4A91).unwrap().components.pop();
        assert!(l.update("11B", 218640, &m, 20.0));
        assert!(l.ensembles[0].secondary.is_empty());
        assert!(!serde_json::to_string(&l.ensembles[0]).unwrap().contains("secondary"));
    }

    #[test]
    fn the_audio_format_stays_while_the_subchannel_does() {
        let mut l = ServiceList::default();
        l.update("11B", 218640, &mux(), 20.0);
        let f = FormatEntry { codec: "HE-AAC v2".into(), sample_rate: 48000, stereo: true };
        assert!(l.set_format("11B", 0x4B6E, 0x4A91, &f));
        assert!(!l.set_format("11B", 0x4B6E, 0x4A91, &f));
        assert!(!l.set_format("11B", 0x4B6E, 0x9999, &f));
        assert!(!l.update("11B", 218640, &mux(), 20.0));
        assert_eq!(l.ensembles[0].services[0].format.as_ref(), Some(&f));
        // another bitrate: the format is not known any more
        let mut m = mux();
        m.subchannels.get_mut(&1).unwrap().bitrate = 72;
        assert!(l.update("11B", 218640, &m, 20.0));
        assert_eq!(l.ensembles[0].services[0].format, None);
    }

    #[test]
    fn new_eid_of_the_same_multiplex_replaces_it() {
        let mut l = ServiceList::default();
        l.update("10C", 213360, &ens(0x3ABC, "MUX B"), 20.0);
        l.update("10C", 213360, &ens(0xC1A5, "MUX B  "), 20.0);
        assert_eq!(l.ensembles.iter().map(|e| e.eid).collect::<Vec<_>>(), vec![0xC1A5]);
        // another multiplex on the channel (DX) stays
        l.update("10C", 213360, &ens(0x6C2D, "MUX C"), 10.0);
        assert_eq!(l.ensembles.len(), 2);
        // both EIds already in the list (stale entry from before the fix)
        l.ensembles.push(EnsembleEntry { eid: 0x3ABC, ..l.ensembles.iter().find(|e| e.eid == 0xC1A5).unwrap().clone() });
        l.update("10C", 213360, &ens(0xC1A5, "MUX B"), 20.0);
        assert!(!l.ensembles.iter().any(|e| e.eid == 0x3ABC));
    }

    #[test]
    fn a_multiplex_not_heard_for_a_day_by_the_scans_leaves_the_list() {
        let mut l = ServiceList::default();
        l.update("5D", 180064, &ens(0x1A01, "FAR AWAY"), 2.0);
        l.update("5D", 180064, &ens(0x2B02, "LOCAL"), 20.0);
        l.update("8B", 197648, &ens(0x3C03, "OTHER"), 20.0);
        let t = now();
        // (an update of the local one would take it out at once: not heard for a day)
        for e in l.ensembles.iter_mut().filter(|e| e.eid == 0x1A01) {
            e.last_seen = t - GONE_AFTER - 60;
        }
        // the scans find only the local one on 5D
        for _ in 0..GONE_MISSES - 1 {
            l.scanned("5D", &[0x2B02]);
        }
        assert!(l.prune_gone(t).is_empty(), "looked for too few times");
        l.scanned("5D", &[0x2B02]);
        let gone = l.prune_gone(t);
        assert_eq!(gone.iter().map(|e| e.eid).collect::<Vec<_>>(), vec![0x1A01]);
        assert_eq!(l.ensembles.iter().map(|e| e.eid).collect::<Vec<_>>(), vec![0x2B02, 0x3C03]);
        // missed many times but heard within the day: stays; heard again: counts anew
        for _ in 0..3 * GONE_MISSES {
            l.scanned("8B", &[]);
        }
        assert!(l.prune_gone(t).is_empty());
        l.update("8B", 197648, &ens(0x3C03, "OTHER"), 20.0);
        assert_eq!(l.ensembles.iter().find(|e| e.eid == 0x3C03).unwrap().misses, 0);
        // a list without the count (an older version) loads with none
        let old: ServiceList = serde_json::from_str(
            r#"{"ensembles":[{"channel":"5D","frequency":180064,"eid":1,"ecc":0,"label":"X","short":"","services":[],"lastSeen":0}]}"#,
        )
        .unwrap();
        assert_eq!(old.ensembles[0].misses, 0);
    }

    /// On the air another multiplex of a channel stays for a day (DX: they
    /// alternate), on a stream it is gone at once.
    #[test]
    fn a_stream_keeps_only_its_multiplex() {
        let mut l = ServiceList::default();
        assert!(l.update("12A", 223936, &mux(), 0.0));
        let mut other = mux();
        other.eid = Some(0x4B6F);
        other.label = Some(Label { text: "MUX B".into(), short: String::new() });
        assert!(l.update("12A", 223936, &other, 0.0));
        assert_eq!(l.ensembles.len(), 2);
        // (heard a day ago: gone with the next update of the channel)
        l.ensembles.iter_mut().find(|e| e.eid == 0x4B6E).unwrap().last_seen = now() - GONE_AFTER - 60;
        let mut kept = l.clone();
        assert!(kept.update("12A", 223936, &other, 0.0));
        assert_eq!(kept.ensembles.iter().map(|e| e.eid).collect::<Vec<_>>(), vec![0x4B6F]);
        assert!(l.alone("12A", 0x4B6F));
        assert_eq!(l.ensembles.iter().map(|e| e.eid).collect::<Vec<_>>(), vec![0x4B6F]);
        assert!(!l.alone("12A", 0x4B6F));
    }

    /// A channel no longer mapped takes its multiplexes along; without a tuner
    /// only the mapped channels keep theirs.
    #[test]
    fn multiplexes_of_a_channel_mapped_no_more_go() {
        let mut l = ServiceList::default();
        assert!(l.update("12A", 223936, &mux(), 0.0));
        let mut other = mux();
        other.eid = Some(0x4B6F);
        assert!(l.update("5D", 180064, &other, 0.0));
        assert!(l.remove_channel("12a"));
        assert!(!l.remove_channel("12A"));
        assert_eq!(l.ensembles.iter().map(|e| e.channel.as_str()).collect::<Vec<_>>(), vec!["5D"]);
        assert!(l.update("12A", 223936, &mux(), 0.0));
        assert!(l.keep_channels(&["5D".to_string(), "8B".to_string()]));
        assert_eq!(l.ensembles.iter().map(|e| e.channel.as_str()).collect::<Vec<_>>(), vec!["5D"]);
        assert!(!l.keep_channels(&["5D".to_string()]));
    }
}
