//! Change tracking of received ensembles ("mux diff"): every stable reception
//! of an ensemble is compared with the previous one and the differences are
//! logged (data/changes.jsonl), offered to the web clients and optionally
//! posted to a Discord webhook (those of a multiplex together, 5 minutes
//! after the first of them).

use magicdab_dab::ensemble::Ensemble;
use magicdab_dab::tables;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct ServiceSnap {
    label: String,
    short: String,
    pty: Option<u8>,
    /// FIG 0/17 says the PTY follows the programme
    #[serde(default)]
    pty_dynamic: bool,
    codec: String,
    bitrate: u16,
    protection: String,
    subch: Option<u8>,
    user_apps: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    label: String,
    short: String,
    services: BTreeMap<String, ServiceSnap>,
    used_cu: u32,
    observations: u32,
    /// sub-channel id -> description (start, size, protection, bitrate)
    #[serde(default)]
    subchannels: BTreeMap<u8, String>,
    #[serde(default)]
    ecc: Option<u8>,
    /// Unix time of the last observation.
    #[serde(default)]
    seen: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    /// serviceAdded, serviceRemoved, label, shortLabel, bitrate, protection, pty, codec,
    /// userApps, ensembleLabel, capacity, linkAdded, linkRemoved, fiAdded, fiRemoved, oeAdded, oeRemoved,
    /// reconfig (announced in the FIC and switched to: the event has its time)
    pub kind: String,
    pub service: Option<String>,
    pub sid: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeEvent {
    pub time: i64,
    pub channel: String,
    pub eid: String,
    pub ensemble: String,
    pub changes: Vec<Change>,
    /// A new multiplex: what its first minute brought (radio/newmux.rs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<Report>,
    /// The DX recording these changes started (a new station, another
    /// line-up: radio/dxrec.rs); a new multiplex has it in its report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording: Option<String>,
}

/// The first minute of a multiplex never heard here: how long and how strong
/// it came, and its transmitters by TII.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// Seconds with synchronisation.
    pub seconds: u32,
    /// Why it ended before the minute: lost (no signal) or retuned.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ended: String,
    pub snr_mean: f32,
    pub snr_max: f32,
    /// Share of the FIBs with a bad CRC, mean.
    pub fib_errors: f32,
    /// ISO code of the country of its ECC and EId.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// The strongest first.
    pub transmitters: Vec<ReportTx>,
    /// The DX recording made of it (radio/dxrec.rs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReportTx {
    /// TII main-sub.
    pub code: String,
    /// Mean level against the strongest transmitter (0 dB).
    pub level: f32,
    /// Its own mean SNR from its TII carriers (tii.rs); missing in older reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snr: Option<f32>,
    /// From the transmitter database, when it has the code.
    pub location: Option<String>,
    pub country: Option<String>,
    pub distance: Option<f64>,
    pub azimuth: Option<f64>,
    pub power_kw: Option<f32>,
}

/// A new service name is reported once it has lasted this long: a label
/// scrolling like an RDS PS never does.
const LABEL_CONFIRM: std::time::Duration = std::time::Duration::from_secs(60);
/// A new PTY is reported once it has lasted this long: many stations change it
/// with the programme (news, then music), flagged as dynamic or not.
const PTY_CONFIRM: std::time::Duration = std::time::Duration::from_secs(3 * 3600);
/// A new structure (services, their codec, bitrate and protection, the
/// sub-channels, the capacity) is reported once the same one has lasted this
/// long: a reception begun anew (a resync, the end of a scan) brings part of
/// the information first, and operators sometimes reconfigure in steps.
const STRUCTURE_CONFIRM: std::time::Duration = std::time::Duration::from_secs(5 * 60);
/// Discord gets the changes of a multiplex this long after the first of them,
/// in one message: a reconfiguration comes in several confirmed steps.
const DISCORD_BATCH: std::time::Duration = std::time::Duration::from_secs(5 * 60);

pub struct ChangeTracker {
    path: PathBuf,
    log: PathBuf,
    snapshots: HashMap<String, Snapshot>,
    pub recent: Vec<ChangeEvent>,
    /// New service names waiting for confirmation: (label, short label, since).
    pending_labels: HashMap<String, (String, String, std::time::Instant)>,
    /// PTY changes waiting for confirmation: key -> (new PTY, since).
    pending_pty: HashMap<String, (Option<u8>, std::time::Instant)>,
    /// New structures waiting for confirmation: ensemble -> (structure, since).
    pending_structure: HashMap<String, (String, std::time::Instant)>,
    /// Started without any snapshot: the first half hour (the first scan)
    /// learns the multiplexes without reporting each of them as new.
    fresh_until: Option<std::time::Instant>,
    /// Changes waiting to be posted to Discord.
    discord: Batch,
    /// The SI of the stations as known (sichanges.rs).
    si: crate::sichanges::SiTracker,
    /// Reconfigurations announced in the FIC and switched to, by channel (unix
    /// time of the switch): the next observation reports their changes at once.
    reconfigured: HashMap<String, i64>,
}

/// A label of random bytes: two or more characters no station name has
/// (controls, the replacement character, symbols of the EBU table such as
/// ¨ ¼ ¤ ¦, and Latin-1 letters from random bytes such as ÿ þ ð).
fn garbled(text: &str) -> bool {
    text.chars().filter(|c| c.is_control() || "\u{FFFD}$¨¼½¾¤¦¯´¸¹²³¬¶ÿþð{}|~^`\\".contains(*c)).count() >= 2
}

fn snapshot_of(ens: &Ensemble) -> Snapshot {
    let mut snap = Snapshot {
        label: ens.label.as_ref().map(|l| l.text.clone()).unwrap_or_default(),
        short: ens.label.as_ref().map(|l| l.short.clone()).unwrap_or_default(),
        used_cu: ens.used_cus(),
        ecc: ens.ecc,
        subchannels: ens
            .subchannels
            .values()
            .map(|sc| (sc.id, format!("start {}, {} CU, {}, {} kbps", sc.start, sc.size, sc.protection_label, sc.bitrate)))
            .collect(),
        ..Default::default()
    };
    for s in ens.services.values() {
        let p = s.primary();
        let sc = p.and_then(|c| c.subch_id).and_then(|id| ens.subchannels.get(&id));
        let codec = match p {
            Some(c) if c.tmid == 0 && c.ctype == 63 => "DAB+",
            Some(c) if c.tmid == 0 => "DAB",
            Some(_) => "data",
            None => "?",
        };
        let mut uas: Vec<String> =
            s.components.iter().flat_map(|c| c.user_apps.iter().map(|u| tables::user_app_name(u.ua_type).to_string())).collect();
        uas.sort();
        uas.dedup();
        snap.services.insert(
            format!("{:04X}", s.sid),
            ServiceSnap {
                label: s.label.as_ref().map(|l| l.text.clone()).unwrap_or_default(),
                short: s.label.as_ref().map(|l| l.short.clone()).unwrap_or_default(),
                pty: s.pty,
                pty_dynamic: s.pty_dynamic,
                codec: codec.to_string(),
                bitrate: sc.map(|x| x.bitrate).unwrap_or(0),
                protection: sc.map(|x| x.protection_label.clone()).unwrap_or_default(),
                subch: sc.map(|x| x.id),
                user_apps: uas,
            },
        );
    }
    snap
}

/// What a structure change is judged by: the services with their codec,
/// bitrate, protection and sub-channel, the sub-channels and the capacity.
fn structure(s: &Snapshot) -> String {
    let services: Vec<String> =
        s.services.iter().map(|(sid, v)| format!("{sid}:{}:{}:{}:{:?}", v.codec, v.bitrate, v.protection, v.subch)).collect();
    let subchannels: Vec<String> = s.subchannels.iter().map(|(id, d)| format!("{id}={d}")).collect();
    format!("{}|{}|{}", services.join(","), subchannels.join(","), s.used_cu)
}

impl ChangeTracker {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("snapshots.json");
        let log = dir.join("changes.jsonl");
        let snapshots: HashMap<String, Snapshot> =
            std::fs::read_to_string(&path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let mut recent: Vec<ChangeEvent> = Vec::new();
        for ev in std::fs::read_to_string(&log).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<ChangeEvent>(l).ok()) {
            // (a report has a line of its own after its event: attach_report)
            if ev.changes.is_empty() && ev.report.is_some() {
                if let Some(e) = recent.iter_mut().rev().find(|e| e.time == ev.time && e.channel == ev.channel && e.eid == ev.eid) {
                    e.report = ev.report;
                }
                continue;
            }
            recent.push(ev);
        }
        if recent.len() > 500 {
            recent.drain(..recent.len() - 500);
        }
        let fresh_until = snapshots.is_empty().then(|| std::time::Instant::now() + std::time::Duration::from_secs(1800));
        let discord = Batch::load(&dir.join("discord-pending.json"));
        ChangeTracker {
            path,
            log,
            snapshots,
            recent,
            pending_labels: HashMap::new(),
            pending_pty: HashMap::new(),
            pending_structure: HashMap::new(),
            fresh_until,
            discord,
            si: crate::sichanges::SiTracker::load(dir),
            reconfigured: HashMap::new(),
        }
    }

    /// A reconfiguration announced in the FIC was switched to on `channel` at
    /// `time` (unix): the next observation of it reports its changes at once, as
    /// an event of that time (the multiplex said so itself: no partial reception).
    /// The EIds of the multiplexes observed on `channel` since `since` (unix
    /// time): the ones that may be on it together (a second multiplex there).
    pub fn eids_on(&self, channel: &str, since: i64) -> Vec<u16> {
        let prefix = format!("{channel}:");
        self.snapshots
            .iter()
            .filter(|(k, s)| s.seen >= since && k.starts_with(&prefix))
            .filter_map(|(k, _)| k[prefix.len()..].split(':').next().and_then(|e| u16::from_str_radix(e, 16).ok()))
            .collect()
    }

    pub fn reconfigured(&mut self, channel: &str, time: i64) {
        self.reconfigured.insert(channel.to_string(), time);
    }

    /// A reconfiguration of `channel` not reported yet.
    pub fn reconfig_pending(&self, channel: &str) -> bool {
        self.reconfigured.contains_key(channel)
    }

    /// Hold an event for Discord: the changes of its multiplex go together
    /// (post_discord) 5 minutes after the first of them.
    pub fn defer(&mut self, ev: &ChangeEvent) {
        self.discord.add(ev, std::time::Instant::now());
        self.discord.save(&self.pending_path());
    }

    /// The events whose 5 minutes are over, one per multiplex.
    pub fn due_for_discord(&mut self) -> Vec<ChangeEvent> {
        let before = self.discord.pending.len();
        let due = self.discord.due(std::time::Instant::now());
        if self.discord.pending.len() != before {
            self.discord.save(&self.pending_path());
        }
        due
    }

    /// The report of a new multiplex onto its event, which it returns; in
    /// the log as a line of its own (the log is only appended to).
    pub fn attach_report(&mut self, time: i64, channel: &str, eid: &str, report: Report) -> Option<ChangeEvent> {
        let ev = self.recent.iter_mut().rev().find(|e| e.time == time && e.channel == channel && e.eid == eid)?;
        ev.report = Some(report);
        let line = ChangeEvent { changes: Vec::new(), ..ev.clone() };
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.log) {
            if let Ok(l) = serde_json::to_string(&line) {
                let _ = writeln!(f, "{l}");
            }
        }
        Some(ev.clone())
    }

    /// The batches waiting for Discord survive a restart (an update installs
    /// itself when nobody listens, possibly right after a change).
    fn pending_path(&self) -> PathBuf {
        self.path.with_file_name("discord-pending.json")
    }

    fn save(&self) {
        if let Ok(s) = serde_json::to_string(&self.snapshots) {
            let tmp = self.path.with_extension("json.tmp");
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(tmp, &self.path);
            }
        }
    }

    /// Compare a stable reception with the stored state. `long` tells whether the
    /// observation lasted long enough to judge slowly repeated information.
    /// `dynamic`: services whose label changes all the time (no label changes reported).
    pub fn observe(
        &mut self,
        channel: &str,
        ens: &Ensemble,
        long: bool,
        dynamic: &[u32],
        mute: &crate::config::NotifyMute,
    ) -> Option<ChangeEvent> {
        let eid = ens.eid?;
        if ens.label.is_none() || ens.ecc.is_none() || ens.services.is_empty() || ens.services.values().any(|s| s.label.is_none()) {
            return None;
        }
        // more capacity than a CIF has, or services without their sub-channel:
        // the database is inconsistent (corrupted FIC data), do not judge it
        if ens.used_cus() > 864
            || ens.services.values().any(|s| s.primary().and_then(|c| c.subch_id).is_some_and(|id| !ens.subchannels.contains_key(&id)))
        {
            return None;
        }
        // a label of random bytes (a corrupted FIG that passed its CRC, such as
        // "Æ$ÿ¨Òð3'3¼m"): the database is not judged until it is gone
        if ens.label.as_ref().is_some_and(|l| garbled(&l.text))
            || ens.services.values().any(|s| s.label.as_ref().is_some_and(|l| garbled(&l.text)))
        {
            return None;
        }
        // a service without its component or an audio one without its
        // sub-channel: the FIC has not come complete yet (a reception begun anew)
        if ens.services.values().any(|s| s.primary().is_none_or(|c| c.tmid == 0 && c.subch_id.is_none())) {
            return None;
        }
        let key = format!("{channel}:{eid:04X}");
        // (from 15 s after the switch, when what it took away is no longer
        // signalled; one of a while ago is reported by the usual rules)
        let announced = self.reconfigured.get(channel).copied().filter(|t| (15..600).contains(&(crate::servicelist::now() - t)));
        let mut new = snapshot_of(ens);
        // a service whose sub-channel is not known yet keeps the one it had: a packet
        // one waits for FIG 0/3, which a weak signal brings late (unknown is no change)
        if let Some(o) = self.snapshots.get(&key) {
            for (sid, s) in new.services.iter_mut() {
                if let Some(os) = o.services.get(sid).filter(|os| s.subch.is_none() && os.subch.is_some()) {
                    s.bitrate = os.bitrate;
                    s.protection = os.protection.clone();
                    s.subch = os.subch;
                }
            }
        }
        let mut changes = Vec::new();
        let mut keep_label: Vec<String> = Vec::new();
        let mut keep_pty: Vec<String> = Vec::new();
        let mut first = !self.snapshots.contains_key(&key);
        // the ensemble of another EId heard here last, compared with until the
        // new one is taken (it stays apart while a new structure waits)
        let mut renumbered: Option<Snapshot> = None;
        if first {
            // another EId on this channel: compared with the ensemble heard there
            // last (a multiplex given a new identity, or another one now)
            let prefix = format!("{channel}:");
            let prev = self
                .snapshots
                .iter()
                .filter(|(k, _)| k.starts_with(&prefix))
                .max_by_key(|(_, s)| s.seen)
                .map(|(k, s)| (k.clone(), s.clone()));
            // the same stations under a new EId are that multiplex renumbered;
            // others are another multiplex (an opening brings a foreign one
            // onto the channel of a local one). Every station of the new one
            // was in the old one: regional multiplexes of one broadcaster share
            // their national stations and differ in the regional one (reported
            // as one renumbered when another came in). At least half of the old
            // ones (the FIC of the new one may not be complete yet; two stations
            // of nine were a test multiplex switched to the real one). Data
            // services aside: their identifiers carry the EId.
            let same_stations = |ps: &Snapshot| {
                // (keys: the SId in hex, four digits for a programme service)
                let audio = |ids: Vec<&String>| -> Vec<String> {
                    let a: Vec<String> = ids.iter().filter(|sid| sid.len() <= 4).map(|sid| sid.to_string()).collect();
                    if a.is_empty() {
                        ids.into_iter().cloned().collect()
                    } else {
                        a
                    }
                };
                let now = audio(new.services.keys().collect());
                let before = audio(ps.services.keys().collect());
                !now.is_empty() && now.iter().all(|sid| before.contains(sid)) && now.len() * 2 >= before.len()
            };
            if let Some((pk, ps)) = prev.filter(|(_, s)| s.seen > 0 && same_stations(s)) {
                changes.push(Change {
                    kind: "ensembleId".into(),
                    service: None,
                    sid: None,
                    from: Some(pk.trim_start_matches(&prefix).to_string()),
                    to: Some(format!("{eid:04X}")),
                });
                renumbered = Some(ps);
                first = false;
            } else if self.fresh_until.is_none_or(|t| std::time::Instant::now() > t) {
                // a multiplex never heard here (e.g. an opening of the band)
                let mut names: Vec<&str> = new.services.values().map(|s| s.label.trim()).collect();
                names.sort_by_key(|n| n.to_lowercase());
                changes.push(Change {
                    kind: "ensembleNew".into(),
                    service: None,
                    sid: None,
                    from: None,
                    to: Some(format!("{} ({}): {}", new.label.trim(), new.services.len(), names.join(", "))),
                });
            }
        }
        if !first {
            if let Some(o) = renumbered.as_ref().or_else(|| self.snapshots.get(&key)) {
                let now = structure(&new);
                if structure(o) != now && announced.is_some() {
                    self.pending_structure.remove(&key);
                } else if structure(o) != now {
                    match self.pending_structure.get(&key) {
                        Some((s, since)) if *s == now && since.elapsed() >= STRUCTURE_CONFIRM => {
                            self.pending_structure.remove(&key);
                        }
                        // (still young: the rest waits for it too)
                        Some((s, _)) if *s == now => return None,
                        _ => {
                            self.pending_structure.insert(key.clone(), (now, std::time::Instant::now()));
                            return None;
                        }
                    }
                } else {
                    // (back as it was: nothing happened)
                    self.pending_structure.remove(&key);
                }
            }
        }
        if let Some(ps) = renumbered {
            self.snapshots.insert(key.clone(), ps);
        }
        let old = self.snapshots.entry(key).or_insert_with(|| Snapshot {
            label: new.label.clone(),
            short: new.short.clone(),
            ..Default::default()
        });
        if !first {
            if old.label != new.label {
                changes.push(Change {
                    kind: "ensembleLabel".into(),
                    service: None,
                    sid: None,
                    from: Some(old.label.clone()),
                    to: Some(new.label.clone()),
                });
            }
            if old.used_cu != 0 && old.used_cu != new.used_cu {
                changes.push(Change {
                    kind: "capacity".into(),
                    service: None,
                    sid: None,
                    from: Some(format!("{} CU", old.used_cu)),
                    to: Some(format!("{} CU", new.used_cu)),
                });
            }
            // which sub-channels changed (with the services using them)
            if !old.subchannels.is_empty() {
                let users = |id: u8| -> Option<String> {
                    let names: Vec<String> = ens
                        .services
                        .values()
                        .filter(|s| s.components.iter().any(|c| c.subch_id == Some(id)))
                        .map(|s| s.label.as_ref().map(|l| l.text.clone()).unwrap_or_else(|| format!("{:04X}", s.sid)))
                        .collect();
                    Some(if names.is_empty() { format!("SubCh {id}") } else { format!("SubCh {id} ({})", names.join(", ")) })
                };
                for (id, d) in &new.subchannels {
                    match old.subchannels.get(id) {
                        None => changes.push(Change {
                            kind: "subchAdded".into(),
                            service: users(*id),
                            sid: None,
                            from: None,
                            to: Some(d.clone()),
                        }),
                        Some(o) if o != d => changes.push(Change {
                            kind: "subchChanged".into(),
                            service: users(*id),
                            sid: None,
                            from: Some(o.clone()),
                            to: Some(d.clone()),
                        }),
                        _ => {}
                    }
                }
                for (id, o) in &old.subchannels {
                    if !new.subchannels.contains_key(id) {
                        changes.push(Change {
                            kind: "subchRemoved".into(),
                            service: Some(format!("SubCh {id}")),
                            sid: None,
                            from: Some(o.clone()),
                            to: None,
                        });
                    }
                }
            }
            for (sid, s) in &new.services {
                match old.services.get(sid) {
                    None => changes.push(Change {
                        kind: "serviceAdded".into(),
                        service: Some(s.label.clone()),
                        sid: Some(sid.clone()),
                        from: None,
                        to: Some(format!("{} {} kbps {}", s.codec, s.bitrate, s.protection)),
                    }),
                    Some(o) => {
                        let mut diff = |kind: &str, a: String, b: String| {
                            if a != b {
                                changes.push(Change {
                                    kind: kind.into(),
                                    service: Some(s.label.clone()),
                                    sid: Some(sid.clone()),
                                    from: Some(a),
                                    to: Some(b),
                                });
                            }
                        };
                        let pkey = format!("{channel}:{eid:04X}:{sid}");
                        let pty_key = format!("{pkey}:pty");
                        let renamed = o.label != s.label || o.short != s.short;
                        if renamed && !dynamic.iter().any(|d| format!("{d:04X}") == *sid) {
                            match self.pending_labels.get(&pkey) {
                                Some((l, sh, t)) if *l == s.label && *sh == s.short => {
                                    if t.elapsed() >= LABEL_CONFIRM {
                                        // a name it has had before: a slot shared by the time of
                                        // day (one station by day, another at night) goes back and
                                        // forth every day, news the first time only
                                        let mux = format!("{:02X}{eid:04X}", ens.ecc.unwrap_or(0));
                                        let had = self
                                            .recent
                                            .iter()
                                            .filter(|e| e.channel == channel && e.eid == mux)
                                            .flat_map(|e| &e.changes)
                                            .filter(|c| c.kind == "label" && c.sid.as_deref() == Some(sid.as_str()))
                                            .any(|c| {
                                                c.from.as_deref() == Some(s.label.as_str()) || c.to.as_deref() == Some(s.label.as_str())
                                            });
                                        if !(had && o.label != s.label) {
                                            diff("label", o.label.clone(), s.label.clone());
                                            diff("shortLabel", o.short.clone(), s.short.clone());
                                        }
                                        self.pending_labels.remove(&pkey);
                                    } else {
                                        keep_label.push(sid.clone());
                                    }
                                }
                                _ => {
                                    self.pending_labels.insert(pkey, (s.label.clone(), s.short.clone(), std::time::Instant::now()));
                                    keep_label.push(sid.clone());
                                }
                            }
                        } else if !renamed {
                            self.pending_labels.remove(&pkey);
                        }
                        diff("codec", o.codec.clone(), s.codec.clone());
                        // (a sub-channel not known before, as a packet service first heard
                        // before its FIG 0/3, is learnt now: "0 kbps -> 16 kbps" is no change)
                        if o.bitrate != 0 {
                            diff("bitrate", format!("{} kbps", o.bitrate), format!("{} kbps", s.bitrate));
                        }
                        if !o.protection.is_empty() {
                            diff("protection", o.protection.clone(), s.protection.clone());
                        }
                        // PTY (FIG 0/17) may simply not have arrived yet: a missing value
                        // counts only after a long observation. A dynamic PTY is followed
                        // silently, other changes once they lasted.
                        if (s.pty.is_some() || long) && o.pty != s.pty && !s.pty_dynamic {
                            match self.pending_pty.get(&pty_key) {
                                Some((p, t)) if *p == s.pty && t.elapsed() >= PTY_CONFIRM => {
                                    diff(
                                        "pty",
                                        o.pty.map(tables::pty_name).unwrap_or("-").to_string(),
                                        s.pty.map(tables::pty_name).unwrap_or("-").to_string(),
                                    );
                                    self.pending_pty.remove(&pty_key);
                                }
                                Some((p, _)) if *p == s.pty => keep_pty.push(sid.clone()),
                                _ => {
                                    self.pending_pty.insert(pty_key, (s.pty, std::time::Instant::now()));
                                    keep_pty.push(sid.clone());
                                }
                            }
                        } else if o.pty == s.pty {
                            self.pending_pty.remove(&pty_key);
                        }
                        // applications (FIG 0/13): a new one is news; one that is missing was
                        // most likely not heard (on a weak multiplex they came and went in
                        // the log, "SlideShow → -" and back), so it is neither reported nor
                        // forgotten (below)
                        let apps = with_new_apps(&o.user_apps, &s.user_apps);
                        if apps.len() > o.user_apps.len() {
                            diff("userApps", o.user_apps.join(", "), apps.join(", "));
                        }
                    }
                }
            }
            for (sid, o) in &old.services {
                if !new.services.contains_key(sid) {
                    // (what it was, as "serviceAdded" tells what it is)
                    changes.push(Change {
                        kind: "serviceRemoved".into(),
                        service: Some(o.label.clone()),
                        sid: Some(sid.clone()),
                        from: Some(format!("{} {} kbps {}", o.codec, o.bitrate, o.protection)),
                        to: None,
                    });
                }
            }
        }
        // (linking, frequency and other ensemble information - FIG 0/6, 0/21,
        // 0/24 - is not reported: it changes too often to be news)
        old.label = new.label.clone();
        old.short = new.short.clone();
        // keep known slow values that this (short) observation did not see yet
        let mut services = new.services;
        // names waiting for confirmation stay as they were
        for sid in &keep_label {
            if let (Some(s), Some(o)) = (services.get_mut(sid), old.services.get(sid)) {
                s.label = o.label.clone();
                s.short = o.short.clone();
            }
        }
        for sid in &keep_pty {
            if let (Some(s), Some(o)) = (services.get_mut(sid), old.services.get(sid)) {
                s.pty = o.pty;
            }
        }
        for (sid, s) in services.iter_mut() {
            if let Some(o) = old.services.get(sid) {
                if !long && s.pty.is_none() {
                    s.pty = o.pty;
                }
                s.user_apps = with_new_apps(&o.user_apps, &s.user_apps);
            }
        }
        old.services = services;
        old.used_cu = new.used_cu;
        old.subchannels = new.subchannels;
        old.ecc = new.ecc;
        old.observations += 1;
        old.seen = crate::servicelist::now();
        self.save();
        // the reconfiguration first, at its time (also with nothing else seen to change)
        let mut time = None;
        if let (Some(t), false) = (announced, first) {
            self.reconfigured.remove(channel);
            changes.insert(0, Change { kind: "reconfig".into(), service: None, sid: None, from: None, to: None });
            time = Some(t);
        }
        self.record(channel, ens, eid, changes, mute, time)
    }

    /// The SI of stations of this multiplex as just received (spi.rs:
    /// si_seen): the changes confirmed now, as an event of the multiplex.
    pub fn observe_si(
        &mut self,
        channel: &str,
        ens: &Ensemble,
        seen: Vec<(u8, u32, crate::sichanges::SiFields)>,
        logos: Vec<(u8, u32, String, String)>,
        shared: Vec<(u8, u32)>,
        mute: &crate::config::NotifyMute,
    ) -> Option<ChangeEvent> {
        let eid = ens.eid?;
        let now = std::time::Instant::now();
        for (ecc, sid) in shared {
            self.si.shared(&format!("{ecc:02X}{sid:04X}"));
        }
        let mut changes = Vec::new();
        // another picture of a logo (of the same size: new sizes are siLogos)
        for (ecc, sid, size, hash) in logos {
            let Some(s) = ens.services.get(&sid) else { continue };
            if self.si.logo_seen(&format!("{ecc:02X}{sid:04X}"), &size, &hash, now) {
                let c = Change {
                    kind: "siLogoImage".into(),
                    service: s.label.as_ref().map(|l| l.text.trim().to_string()),
                    sid: Some(format!("{sid:04X}")),
                    from: None,
                    to: Some(size),
                };
                merge(&mut changes, c);
            }
        }
        for (ecc, sid, fields) in seen {
            // (a document may describe the stations of other multiplexes too)
            let Some(s) = ens.services.get(&sid) else { continue };
            let found = self.si.seen(&format!("{ecc:02X}{sid:04X}"), fields, now);
            let name = s.label.as_ref().map(|l| l.text.trim().to_string());
            changes.extend(found.into_iter().map(|(kind, from, to)| Change {
                kind: kind.into(),
                service: name.clone(),
                sid: Some(format!("{sid:04X}")),
                from: Some(from),
                to: Some(to),
            }));
        }
        self.record(channel, ens, eid, changes, mute, None)
    }

    /// Changes of a multiplex as an event: in the log and the recent ones,
    /// unless the admin chose not to hear about them.
    fn record(
        &mut self,
        channel: &str,
        ens: &Ensemble,
        eid: u16,
        mut changes: Vec<Change>,
        mute: &crate::config::NotifyMute,
        time: Option<i64>,
    ) -> Option<ChangeEvent> {
        // what the admin chose not to hear about (the state stays current)
        let ens_id = format!("{:02X}{eid:04X}", ens.ecc.unwrap_or(0));
        if mute.ensembles.iter().any(|m| m.id == ens_id) {
            changes.clear();
        }
        changes.retain(|c| c.sid.as_ref().is_none_or(|sid| !mute.services.iter().any(|m| m.id == *sid)));
        if changes.is_empty() {
            return None;
        }
        let ev = ChangeEvent {
            time: time.unwrap_or_else(crate::servicelist::now),
            channel: channel.to_string(),
            eid: ens_id,
            ensemble: ens.label.as_ref().map(|l| l.text.clone()).unwrap_or_default(),
            changes,
            report: None,
            recording: None,
        };
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.log) {
            if let Ok(l) = serde_json::to_string(&ev) {
                let _ = writeln!(f, "{l}");
            }
        }
        self.recent.push(ev.clone());
        if self.recent.len() > 500 {
            self.recent.remove(0);
        }
        Some(ev)
    }
}

/// Events held back for Discord, the changes of a multiplex merged into one.
#[derive(Default)]
struct Batch {
    /// Per multiplex: the merged event and the time of its first change.
    pending: Vec<(String, ChangeEvent, std::time::Instant)>,
}

impl Batch {
    /// As saved: the first change's time in unix seconds.
    fn load(path: &Path) -> Batch {
        let Some(items) = std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str::<Vec<(String, ChangeEvent, i64)>>(&s).ok())
        else {
            return Batch::default();
        };
        let (now, unix) = (std::time::Instant::now(), crate::servicelist::now());
        let pending = items
            .into_iter()
            .map(|(k, ev, since)| (k, ev, now.checked_sub(std::time::Duration::from_secs((unix - since).max(0) as u64)).unwrap_or(now)))
            .collect();
        Batch { pending }
    }

    fn save(&self, path: &Path) {
        if self.pending.is_empty() {
            let _ = std::fs::remove_file(path);
            return;
        }
        let unix = crate::servicelist::now();
        let items: Vec<(&String, &ChangeEvent, i64)> =
            self.pending.iter().map(|(k, ev, since)| (k, ev, unix - since.elapsed().as_secs() as i64)).collect();
        if let Ok(s) = serde_json::to_string(&items) {
            let _ = std::fs::write(path, s);
        }
    }

    fn add(&mut self, ev: &ChangeEvent, now: std::time::Instant) {
        let key = format!("{}:{}", ev.channel, ev.eid);
        let i = match self.pending.iter().position(|(k, _, _)| *k == key) {
            Some(i) => i,
            None => {
                self.pending.push((key, ChangeEvent { changes: Vec::new(), ..ev.clone() }, now));
                self.pending.len() - 1
            }
        };
        let held = &mut self.pending[i].1;
        held.ensemble = ev.ensemble.clone();
        if ev.recording.is_some() {
            held.recording = ev.recording.clone();
        }
        for c in &ev.changes {
            merge(&mut held.changes, c.clone());
        }
    }

    /// The events whose time is up, dropped when nothing is left of them.
    fn due(&mut self, now: std::time::Instant) -> Vec<ChangeEvent> {
        let mut due = Vec::new();
        self.pending.retain(|(_, ev, since)| {
            let keep = now < *since + DISCORD_BATCH;
            if !keep && !ev.changes.is_empty() {
                due.push(ev.clone());
            }
            keep
        });
        due
    }
}

/// What a change is about: a service (its SId), a sub-channel ("SubCh 3") or
/// the ensemble ("").
fn subject(c: &Change) -> String {
    match (&c.sid, &c.service) {
        (Some(sid), _) => sid.clone(),
        (None, Some(s)) if c.kind.starts_with("subch") => s.split('(').next().unwrap_or("").trim().to_string(),
        _ => String::new(),
    }
}

/// The net effect of a change on those collected before it: a value changed
/// twice counts once (A→B, B→C: A→C) or not at all (A→B, B→A); what came
/// and went again never was; what went and came back as it was never left.
fn merge(into: &mut Vec<Change>, c: Change) {
    let what = subject(&c);
    match c.kind.as_str() {
        "ensembleNew" | "test" => into.push(c),
        "serviceAdded" | "subchAdded" => {
            let removed = c.kind.replace("Added", "Removed");
            match into.iter().position(|p| p.kind == removed && subject(p) == what && p.from == c.to) {
                Some(i) => {
                    let gone = into.remove(i);
                    // (back under another name: renamed)
                    if gone.service != c.service && c.kind == "serviceAdded" {
                        into.push(Change {
                            kind: "label".into(),
                            service: c.service.clone(),
                            sid: c.sid,
                            from: gone.service,
                            to: c.service,
                        });
                    }
                }
                None => into.push(c),
            }
        }
        // new pictures of logos of a station: their sizes together
        "siLogoImage" => match into.iter_mut().find(|p| p.kind == c.kind && subject(p) == what) {
            Some(p) => {
                let mut sizes: Vec<String> = p.to.iter().chain(c.to.iter()).flat_map(|t| t.split(", ")).map(String::from).collect();
                sizes.sort();
                sizes.dedup();
                p.to = Some(sizes.join(", "));
            }
            None => into.push(c),
        },
        "serviceRemoved" | "subchRemoved" => {
            // whatever happened to it before does not matter any more
            let added = c.kind.replace("Removed", "Added");
            let came = into.iter().any(|p| p.kind == added && subject(p) == what);
            into.retain(|p| subject(p) != what);
            if !came {
                into.push(c);
            }
        }
        _ => match into.iter().position(|p| p.kind == c.kind && subject(p) == what) {
            Some(i) => {
                into[i].to = c.to;
                into[i].service = c.service;
                if into[i].from == into[i].to {
                    into.remove(i);
                }
            }
            None => into.push(c),
        },
    }
}

/// The changes in a few lines: what came and what went in one line each, the
/// changes of a service together; the technical ones (sub-channels, capacity)
/// are left to the Changes view.
/// A Discord webhook: nothing else gets the reports (an admin's address
/// would reach any server, the ones of the server's own network too).
pub fn webhook_ok(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split('/').next().unwrap_or("");
    matches!(host, "discord.com" | "discordapp.com" | "canary.discord.com" | "ptb.discord.com")
        && rest[host.len()..].starts_with("/api/webhooks/")
}

/// Text from the air in a Discord message: its markdown characters escaped
/// (a label `[a](http://a.example)` would be a link), and `:` too, so an
/// address is not made one either.
fn md(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '*' | '_' | '~' | '`' | '|' | '>' | '<' | '[' | ']' | '(' | ')' | '#' | '@' | ':') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The words of the Discord messages in one language (Settings, Internet,
/// "Language" of the notifications).
pub struct Words {
    open: &'static str,
    close: &'static str,
    new_mux: &'static str,
    eid: &'static str,
    mux_label: &'static str,
    added: &'static str,
    removed: &'static str,
    label: &'static str,
    short: &'static str,
    apps: &'static str,
    si_short: &'static str,
    si_name: &'static str,
    si_long: &'static str,
    si_no_desc: &'static str,
    si_desc: &'static str,
    si_genres: &'static str,
    si_links: &'static str,
    si_logos: &'static str,
    si_new_logo: &'static str,
    test: &'static str,
    snr_mean: &'static str,
    over: &'static str,
    then_lost: &'static str,
    then_retuned: &'static str,
    fic_errors: &'static str,
    tii_none: &'static str,
    not_in_db: &'static str,
    and_more: &'static str,
    more: &'static str,
    recording: &'static str,
}

pub const PL: Words = Words {
    open: "„",
    close: "”",
    new_mux: "🆕 nowy multipleks",
    eid: "🆔 EId multipleksu",
    mux_label: "✏️ nazwa multipleksu",
    added: "➕ nowe",
    removed: "➖ zniknęły",
    label: "nazwa",
    short: "skrót",
    apps: "aplikacje",
    si_short: "SI nazwa krótka",
    si_name: "SI nazwa",
    si_long: "SI nazwa długa",
    si_no_desc: "SI bez opisu",
    si_desc: "SI opis",
    si_genres: "SI gatunki",
    si_links: "SI linki",
    si_logos: "SI logo",
    si_new_logo: "SI nowe logo",
    test: "🔔 test webhooka, działa",
    snr_mean: "SNR śr.",
    over: "przez",
    then_lost: "potem zanik",
    then_retuned: "potem przestrojony",
    fic_errors: "błędy FIC",
    tii_none: "nic nie odebrano",
    not_in_db: "nie ma w bazie",
    and_more: "i",
    more: "więcej",
    recording: "nagranie",
};

pub const EN: Words = Words {
    open: "“",
    close: "”",
    new_mux: "🆕 new multiplex",
    eid: "🆔 multiplex EId",
    mux_label: "✏️ multiplex name",
    added: "➕ new",
    removed: "➖ gone",
    label: "name",
    short: "short name",
    apps: "applications",
    si_short: "SI short name",
    si_name: "SI name",
    si_long: "SI long name",
    si_no_desc: "SI without description",
    si_desc: "SI description",
    si_genres: "SI genres",
    si_links: "SI links",
    si_logos: "SI logo",
    si_new_logo: "SI new logo",
    test: "🔔 webhook test, it works",
    snr_mean: "SNR avg",
    over: "over",
    then_lost: "then lost",
    then_retuned: "then retuned",
    fic_errors: "FIC errors",
    tii_none: "none received",
    not_in_db: "not in the database",
    and_more: "and",
    more: "more",
    recording: "recording",
};

pub const DE: Words = Words {
    open: "„",
    close: "“",
    new_mux: "🆕 neuer Multiplex",
    eid: "🆔 EId des Multiplex",
    mux_label: "✏️ Name des Multiplex",
    added: "➕ neu",
    removed: "➖ weg",
    label: "Name",
    short: "Kurzname",
    apps: "Anwendungen",
    si_short: "SI Kurzname",
    si_name: "SI Name",
    si_long: "SI langer Name",
    si_no_desc: "SI ohne Beschreibung",
    si_desc: "SI Beschreibung",
    si_genres: "SI Genres",
    si_links: "SI Links",
    si_logos: "SI Logo",
    si_new_logo: "SI neues Logo",
    test: "🔔 Webhook-Test, funktioniert",
    snr_mean: "SNR Mittel",
    over: "über",
    then_lost: "dann weg",
    then_retuned: "dann umgestimmt",
    fic_errors: "FIC-Fehler",
    tii_none: "nichts empfangen",
    not_in_db: "nicht in der Datenbank",
    and_more: "und",
    more: "weitere",
    recording: "Aufnahme",
};

pub const NL: Words = Words {
    open: "‘",
    close: "’",
    new_mux: "🆕 nieuwe multiplex",
    eid: "🆔 EId van de multiplex",
    mux_label: "✏️ naam van de multiplex",
    added: "➕ nieuw",
    removed: "➖ verdwenen",
    label: "naam",
    short: "korte naam",
    apps: "toepassingen",
    si_short: "SI korte naam",
    si_name: "SI naam",
    si_long: "SI lange naam",
    si_no_desc: "SI zonder beschrijving",
    si_desc: "SI beschrijving",
    si_genres: "SI genres",
    si_links: "SI links",
    si_logos: "SI logo",
    si_new_logo: "SI nieuw logo",
    test: "🔔 webhooktest, het werkt",
    snr_mean: "SNR gem.",
    over: "over",
    then_lost: "daarna weg",
    then_retuned: "daarna omgeschakeld",
    fic_errors: "FIC-fouten",
    tii_none: "niets ontvangen",
    not_in_db: "niet in de database",
    and_more: "en",
    more: "meer",
    recording: "opname",
};

pub const FR: Words = Words {
    open: "« ",
    close: " »",
    new_mux: "🆕 nouveau multiplex",
    eid: "🆔 EId du multiplex",
    mux_label: "✏️ nom du multiplex",
    added: "➕ nouveau",
    removed: "➖ disparu",
    label: "nom",
    short: "nom court",
    apps: "applications",
    si_short: "SI nom court",
    si_name: "SI nom",
    si_long: "SI nom long",
    si_no_desc: "SI sans description",
    si_desc: "SI description",
    si_genres: "SI genres",
    si_links: "SI liens",
    si_logos: "SI logo",
    si_new_logo: "SI nouveau logo",
    test: "🔔 test du webhook, ça fonctionne",
    snr_mean: "SNR moy.",
    over: "sur",
    then_lost: "puis perdu",
    then_retuned: "puis changement de canal",
    fic_errors: "erreurs FIC",
    tii_none: "rien reçu",
    not_in_db: "absent de la base",
    and_more: "et",
    more: "de plus",
    recording: "enregistrement",
};

pub const CS: Words = Words {
    open: "„",
    close: "“",
    new_mux: "🆕 nový multiplex",
    eid: "🆔 EId multiplexu",
    mux_label: "✏️ název multiplexu",
    added: "➕ nové",
    removed: "➖ zmizely",
    label: "název",
    short: "krátký název",
    apps: "aplikace",
    si_short: "SI krátký název",
    si_name: "SI název",
    si_long: "SI dlouhý název",
    si_no_desc: "SI bez popisu",
    si_desc: "SI popis",
    si_genres: "SI žánry",
    si_links: "SI odkazy",
    si_logos: "SI logo",
    si_new_logo: "SI nové logo",
    test: "🔔 test webhooku, funguje",
    snr_mean: "SNR prům.",
    over: "během",
    then_lost: "potom ztracen",
    then_retuned: "potom přeladěno",
    fic_errors: "chyby FIC",
    tii_none: "nic nepřijato",
    not_in_db: "není v databázi",
    and_more: "a",
    more: "další",
    recording: "nahrávka",
};

pub const SK: Words = Words {
    open: "„",
    close: "“",
    new_mux: "🆕 nový multiplex",
    eid: "🆔 EId multiplexu",
    mux_label: "✏️ názov multiplexu",
    added: "➕ nové",
    removed: "➖ zmizli",
    label: "názov",
    short: "krátky názov",
    apps: "aplikácie",
    si_short: "SI krátky názov",
    si_name: "SI názov",
    si_long: "SI dlhý názov",
    si_no_desc: "SI bez popisu",
    si_desc: "SI popis",
    si_genres: "SI žánre",
    si_links: "SI odkazy",
    si_logos: "SI logo",
    si_new_logo: "SI nové logo",
    test: "🔔 test webhooku, funguje",
    snr_mean: "SNR priem.",
    over: "počas",
    then_lost: "potom stratený",
    then_retuned: "potom preladené",
    fic_errors: "chyby FIC",
    tii_none: "nič neprijaté",
    not_in_db: "nie je v databáze",
    and_more: "a",
    more: "ďalšie",
    recording: "nahrávka",
};

pub const IT: Words = Words {
    open: "“",
    close: "”",
    new_mux: "🆕 nuovo multiplex",
    eid: "🆔 EId del multiplex",
    mux_label: "✏️ nome del multiplex",
    added: "➕ nuove",
    removed: "➖ sparite",
    label: "nome",
    short: "nome breve",
    apps: "applicazioni",
    si_short: "SI nome breve",
    si_name: "SI nome",
    si_long: "SI nome lungo",
    si_no_desc: "SI senza descrizione",
    si_desc: "SI descrizione",
    si_genres: "SI generi",
    si_links: "SI link",
    si_logos: "SI logo",
    si_new_logo: "SI nuovo logo",
    test: "🔔 prova del webhook, funziona",
    snr_mean: "SNR medio",
    over: "in",
    then_lost: "poi perso",
    then_retuned: "poi risintonizzato",
    fic_errors: "errori FIC",
    tii_none: "nessuno ricevuto",
    not_in_db: "non nel database",
    and_more: "e altri",
    more: "",
    recording: "registrazione",
};

pub const ES: Words = Words {
    open: "“",
    close: "”",
    new_mux: "🆕 múltiplex nuevo",
    eid: "🆔 EId del múltiplex",
    mux_label: "✏️ nombre del múltiplex",
    added: "➕ nuevas",
    removed: "➖ desaparecidas",
    label: "nombre",
    short: "nombre corto",
    apps: "aplicaciones",
    si_short: "SI nombre corto",
    si_name: "SI nombre",
    si_long: "SI nombre largo",
    si_no_desc: "SI sin descripción",
    si_desc: "SI descripción",
    si_genres: "SI géneros",
    si_links: "SI enlaces",
    si_logos: "SI logo",
    si_new_logo: "SI logo nuevo",
    test: "🔔 prueba del webhook, funciona",
    snr_mean: "SNR medio",
    over: "en",
    then_lost: "luego perdido",
    then_retuned: "luego resintonizado",
    fic_errors: "errores FIC",
    tii_none: "no se recibió nada",
    not_in_db: "no está en la base de datos",
    and_more: "y",
    more: "más",
    recording: "grabación",
};

pub const HR: Words = Words {
    open: "„",
    close: "”",
    new_mux: "🆕 novi multipleks",
    eid: "🆔 EId multipleksa",
    mux_label: "✏️ ime multipleksa",
    added: "➕ nove",
    removed: "➖ nestale",
    label: "ime",
    short: "kratko ime",
    apps: "aplikacije",
    si_short: "SI kratko ime",
    si_name: "SI ime",
    si_long: "SI dugo ime",
    si_no_desc: "SI bez opisa",
    si_desc: "SI opis",
    si_genres: "SI žanrovi",
    si_links: "SI poveznice",
    si_logos: "SI logo",
    si_new_logo: "SI novi logo",
    test: "🔔 test webhooka, radi",
    snr_mean: "SNR prosj.",
    over: "tijekom",
    then_lost: "zatim izgubljen",
    then_retuned: "zatim preugođeno",
    fic_errors: "FIC greške",
    tii_none: "ništa nije primljeno",
    not_in_db: "nije u bazi",
    and_more: "i još",
    more: "",
    recording: "snimka",
};

pub const NB: Words = Words {
    open: "«",
    close: "»",
    new_mux: "🆕 ny multipleks",
    eid: "🆔 multipleksens EId",
    mux_label: "✏️ multipleksens navn",
    added: "➕ nye",
    removed: "➖ borte",
    label: "navn",
    short: "kortnavn",
    apps: "applikasjoner",
    si_short: "SI kortnavn",
    si_name: "SI navn",
    si_long: "SI langt navn",
    si_no_desc: "SI uten beskrivelse",
    si_desc: "SI beskrivelse",
    si_genres: "SI sjangre",
    si_links: "SI lenker",
    si_logos: "SI logo",
    si_new_logo: "SI ny logo",
    test: "🔔 webhooktest, det virker",
    snr_mean: "SNR snitt",
    over: "over",
    then_lost: "så borte",
    then_retuned: "så byttet kanal",
    fic_errors: "FIC-feil",
    tii_none: "ingenting mottatt",
    not_in_db: "ikke i databasen",
    and_more: "og",
    more: "til",
    recording: "opptak",
};

pub const DA: Words = Words {
    open: "»",
    close: "«",
    new_mux: "🆕 ny multiplex",
    eid: "🆔 multiplexens EId",
    mux_label: "✏️ multiplexens navn",
    added: "➕ nye",
    removed: "➖ forsvundet",
    label: "navn",
    short: "kort navn",
    apps: "applikationer",
    si_short: "SI kort navn",
    si_name: "SI navn",
    si_long: "SI langt navn",
    si_no_desc: "SI uden beskrivelse",
    si_desc: "SI beskrivelse",
    si_genres: "SI genrer",
    si_links: "SI links",
    si_logos: "SI logo",
    si_new_logo: "SI nyt logo",
    test: "🔔 webhooktest, det virker",
    snr_mean: "SNR gns.",
    over: "over",
    then_lost: "derefter tabt",
    then_retuned: "derefter skiftet kanal",
    fic_errors: "FIC-fejl",
    tii_none: "intet modtaget",
    not_in_db: "ikke i databasen",
    and_more: "og",
    more: "mere",
    recording: "optagelse",
};

pub const SV: Words = Words {
    open: "”",
    close: "”",
    new_mux: "🆕 ny multiplex",
    eid: "🆔 multiplexens EId",
    mux_label: "✏️ multiplexens namn",
    added: "➕ nya",
    removed: "➖ försvunna",
    label: "namn",
    short: "kort namn",
    apps: "applikationer",
    si_short: "SI kort namn",
    si_name: "SI namn",
    si_long: "SI långt namn",
    si_no_desc: "SI utan beskrivning",
    si_desc: "SI beskrivning",
    si_genres: "SI genrer",
    si_links: "SI länkar",
    si_logos: "SI logotyp",
    si_new_logo: "SI ny logotyp",
    test: "🔔 webhooktest, det fungerar",
    snr_mean: "SNR medel",
    over: "under",
    then_lost: "sedan förlorad",
    then_retuned: "sedan bytt kanal",
    fic_errors: "FIC-fel",
    tii_none: "inget mottaget",
    not_in_db: "inte i databasen",
    and_more: "och",
    more: "till",
    recording: "inspelning",
};

pub const BG: Words = Words {
    open: "„",
    close: "“",
    new_mux: "🆕 нов мултиплекс",
    eid: "🆔 EId на мултиплекса",
    mux_label: "✏️ име на мултиплекса",
    added: "➕ нови",
    removed: "➖ изчезнали",
    label: "име",
    short: "кратко име",
    apps: "приложения",
    si_short: "SI кратко име",
    si_name: "SI име",
    si_long: "SI дълго име",
    si_no_desc: "SI без описание",
    si_desc: "SI описание",
    si_genres: "SI жанрове",
    si_links: "SI връзки",
    si_logos: "SI лого",
    si_new_logo: "SI ново лого",
    test: "🔔 тест на webhook, работи",
    snr_mean: "SNR ср.",
    over: "за",
    then_lost: "после изгубен",
    then_retuned: "после пренастроен",
    fic_errors: "FIC грешки",
    tii_none: "нищо не е получено",
    not_in_db: "няма го в базата данни",
    and_more: "и още",
    more: "",
    recording: "запис",
};

/// The languages of the messages (Words::of).
pub const LANGS: [&str; 14] = ["pl", "en", "de", "nl", "fr", "cs", "sk", "it", "es", "hr", "nb", "da", "sv", "bg"];

/// Webhooks at most: one's own channel, a shared one and a few more.
pub const MAX_WEBHOOKS: usize = 4;

/// The webhooks as the interface sends them: it never has their addresses,
/// so one it keeps comes with its `id` (its place in the list it was sent)
/// and no `url`; a new one has its `url`. True with the list: an address
/// that is no webhook (left out, or the saved one kept).
pub fn webhooks_from(list: &[serde_json::Value], saved: &[crate::config::Webhook]) -> (Vec<crate::config::Webhook>, bool) {
    let mut out: Vec<crate::config::Webhook> = Vec::new();
    let mut invalid = false;
    for w in list.iter().take(MAX_WEBHOOKS) {
        let url = w["url"].as_str().map(str::trim).unwrap_or("");
        let kept = w["id"].as_u64().and_then(|i| saved.get(i as usize)).map(|k| k.url.clone());
        let url = if webhook_ok(url) {
            url.to_string()
        } else {
            invalid |= !url.is_empty();
            match kept {
                Some(k) => k,
                None => continue,
            }
        };
        // (one channel twice: its messages once)
        if out.iter().any(|x| x.url == url) {
            continue;
        }
        let lang = w["lang"].as_str().filter(|l| LANGS.contains(l)).map(String::from);
        out.push(crate::config::Webhook { url, lang });
    }
    (out, invalid)
}

impl Words {
    /// By the language code of the settings; English when none is chosen.
    pub fn of(lang: Option<&str>) -> &'static Words {
        match lang {
            Some("pl") => &PL,
            Some("de") => &DE,
            Some("nl") => &NL,
            Some("fr") => &FR,
            Some("cs") => &CS,
            Some("sk") => &SK,
            Some("it") => &IT,
            Some("es") => &ES,
            Some("hr") => &HR,
            Some("nb") => &NB,
            Some("da") => &DA,
            Some("sv") => &SV,
            Some("bg") => &BG,
            _ => &EN,
        }
    }

    fn quoted(&self, s: &str) -> String {
        format!("{}{s}{}", self.open, self.close)
    }
}

/// Where the messages go: the webhook, the name of this server, the language.
pub struct Hook<'a> {
    pub url: &'a str,
    pub station: &'a str,
    pub words: &'static Words,
}

impl<'a> Hook<'a> {
    /// Every webhook of the settings.
    pub fn all(s: &'a crate::config::Settings) -> Vec<Hook<'a>> {
        s.discord_webhooks.iter().map(|w| Hook { url: &w.url, station: &s.station_name, words: Words::of(w.lang.as_deref()) }).collect()
    }
}

fn discord_lines(ev: &ChangeEvent, w: &Words) -> Vec<String> {
    let text = |v: &Option<String>| md(v.as_deref().unwrap_or_default());
    let name = |c: &Change| format!("**{}**", md(c.service.as_deref().map(str::trim).unwrap_or("?")));
    let mut lines = Vec::new();
    for c in &ev.changes {
        match c.kind.as_str() {
            "ensembleNew" => lines.push(format!("{}: {}", w.new_mux, text(&c.to))),
            "ensembleId" => lines.push(format!("{}: {} → {}", w.eid, text(&c.from), text(&c.to))),
            "ensembleLabel" => lines.push(format!("{}: {} → {}", w.mux_label, w.quoted(&text(&c.from)), w.quoted(&text(&c.to)))),
            "test" => lines.push(w.test.to_string()),
            _ => {}
        }
    }
    let added: Vec<String> = ev
        .changes
        .iter()
        .filter(|c| c.kind == "serviceAdded")
        .map(|c| format!("{} ({}{})", name(c), c.sid.as_deref().map(|s| format!("{s}, ")).unwrap_or_default(), text(&c.to)))
        .collect();
    if !added.is_empty() {
        lines.push(format!("{}: {}", w.added, added.join(", ")));
    }
    let removed: Vec<String> = ev.changes.iter().filter(|c| c.kind == "serviceRemoved").map(name).collect();
    if !removed.is_empty() {
        lines.push(format!("{}: {}", w.removed, removed.join(", ")));
    }
    // the rest by service, in the order they came
    let mut services: Vec<(String, Vec<String>)> = Vec::new();
    for c in &ev.changes {
        let (from, to) = (text(&c.from), text(&c.to));
        let (qf, qt) = (w.quoted(&from), w.quoted(&to));
        let part = match c.kind.as_str() {
            "label" => format!("{} {qf} → {qt}", w.label),
            "shortLabel" => format!("{} {qf} → {qt}", w.short),
            "codec" | "bitrate" | "protection" => format!("{from} → {to}"),
            "pty" => format!("PTY {from} → {to}"),
            "userApps" => format!("{}: {} → {}", w.apps, or_dash(&from), or_dash(&to)),
            // the service information (SPI SI): sichanges.rs
            "siShortName" => format!("{} {qf} → {qt}", w.si_short),
            "siMediumName" => format!("{} {qf} → {qt}", w.si_name),
            "siLongName" => format!("{} {qf} → {qt}", w.si_long),
            "siDescription" if to.is_empty() => w.si_no_desc.to_string(),
            "siDescription" => format!("{}: {}", w.si_desc, w.quoted(&short_text(&to, 200))),
            "siGenres" => format!("{}: {} → {}", w.si_genres, or_dash(&genre_names(&from)), or_dash(&genre_names(&to))),
            "siLinks" => format!("{}: {} → {}", w.si_links, or_dash(&from), or_dash(&to)),
            "siLogos" => format!("{}: {} → {}", w.si_logos, or_dash(&from), or_dash(&to)),
            "siLogoImage" => format!("{} {to}", w.si_new_logo),
            "siRadioDns" => format!("SI RadioDNS: {} → {}", or_dash(&from), or_dash(&to)),
            _ => continue,
        };
        let who = name(c);
        match services.iter_mut().find(|(n, _)| *n == who) {
            Some((_, parts)) => parts.push(part),
            None => services.push((who, vec![part])),
        }
    }
    for (who, parts) in services {
        lines.push(format!("🔄 {who}: {}", parts.join(", ")));
    }
    lines
}

/// Genres as sichanges.rs keeps them (codes, or names), by their names.
fn genre_names(list: &str) -> String {
    list.split(", ").filter(|g| !g.is_empty()).map(magicdab_dab::genres::genre_label).collect::<Vec<_>>().join(", ")
}

fn or_dash(s: &str) -> &str {
    if s.is_empty() {
        "-"
    } else {
        s
    }
}

/// At most `max` characters, with an ellipsis when cut.
fn short_text(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// The Discord message of a new multiplex, for its report (discord_report).
#[derive(Default)]
pub struct Posted {
    /// The posting is over (sent or failed).
    done: bool,
    /// The id and text of the last message posted.
    last: Option<(String, String)>,
    /// Discord did not take a message.
    pub failed: bool,
}

impl Posted {
    /// Sent or failed: whether it went.
    pub fn outcome(&self) -> Option<bool> {
        self.done.then_some(!self.failed)
    }
}

pub type DiscordMsg = std::sync::Arc<parking_lot::Mutex<Posted>>;

/// The messages of one event, by the address of their webhook (post_discord_all).
pub type DiscordMsgs = Vec<(String, DiscordMsg)>;

/// An event to every webhook (post_discord).
pub fn post_discord_all(hooks: &[Hook], base: Option<&str>, ev: &ChangeEvent) -> DiscordMsgs {
    hooks.iter().map(|h| (h.url.to_string(), post_discord(h, base, ev))).collect()
}

/// The report of a new multiplex to every webhook (discord_report): into
/// the message posted to it, as one of its own to a webhook added since.
pub fn discord_report_all(hooks: &[Hook], base: Option<&str>, ev: &ChangeEvent, posted: &DiscordMsgs) {
    for h in hooks {
        let msg = posted.iter().find(|(url, _)| url == h.url).map(|(_, m)| m.clone());
        let msg = msg.unwrap_or_else(|| DiscordMsg::new(parking_lot::Mutex::new(Posted { done: true, ..Default::default() })));
        discord_report(h, base, ev, msg);
    }
}

fn discord_header(station: &str, ev: &ChangeEvent) -> String {
    format!("**{}, {}**, {} ({})", md(station), ev.channel, md(ev.ensemble.trim()), ev.eid)
}

/// The webhook's URL with `path` after it and `query` among its parameters
/// (that of a thread has ?thread_id=...).
fn webhook_url(webhook: &str, path: &str, query: &str) -> String {
    let (base, q) = webhook.split_once('?').unwrap_or((webhook, ""));
    let q: Vec<&str> = [q, query].into_iter().filter(|x| !x.is_empty()).collect();
    format!("{}{path}{}{}", base.trim_end_matches('/'), if q.is_empty() { "" } else { "?" }, q.join("&"))
}

/// Sends a message (or its new text); the id of the message when Discord
/// gives it (?wait=true).
fn discord_send(req: ureq::RequestBuilder<ureq::typestate::WithBody>, body: serde_json::Value) -> Result<Option<String>, ureq::Error> {
    let mut resp = req
        .header("Content-Type", "application/json")
        .config()
        .timeout_global(Some(std::time::Duration::from_secs(20)))
        .build()
        .send(body.to_string())?;
    let data = resp.body_mut().with_config().limit(1 << 20).read_to_vec().unwrap_or_default();
    Ok(serde_json::from_slice::<serde_json::Value>(&data).ok().and_then(|v| v["id"].as_str().map(str::to_string)))
}

/// Post a change event to a Discord webhook (in a background thread).
/// `base`: the public address of this server, for the link to a recording.
pub fn post_discord(hook: &Hook, base: Option<&str>, ev: &ChangeEvent) -> DiscordMsg {
    let posted = DiscordMsg::default();
    let body = discord_lines(ev, hook.words);
    // (only sub-channels or capacity: the Changes view has them)
    if !webhook_ok(hook.url) || body.is_empty() {
        let mut p = posted.lock();
        p.done = true;
        p.failed = !webhook_ok(hook.url);
        drop(p);
        return posted;
    }
    let mut lines = vec![discord_header(hook.station, ev)];
    lines.extend(body);
    lines.extend(recording_line(ev.recording.as_deref(), base, hook.words));
    // Discord limits messages to 2000 characters
    let mut messages = Vec::new();
    let mut cur = String::new();
    for l in lines {
        if cur.len() + l.len() + 1 > 1900 {
            messages.push(std::mem::take(&mut cur));
        }
        cur.push_str(&l);
        cur.push('\n');
    }
    if !cur.is_empty() {
        messages.push(cur);
    }
    let url = webhook_url(hook.url, "", "wait=true");
    let msg = posted.clone();
    std::thread::spawn(move || {
        for m in messages {
            // labels come from the air: "@everyone" in one must not ping the server
            let body = serde_json::json!({"username": "MagicDAB", "content": m, "allowed_mentions": {"parse": []}});
            match discord_send(ureq::post(&url), body) {
                Ok(id) => msg.lock().last = id.map(|id| (id, m)),
                Err(e) => {
                    log::warn!("Discord webhook failed: {e}");
                    let mut p = msg.lock();
                    p.last = None;
                    p.failed = true;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(700));
        }
        msg.lock().done = true;
    });
    posted
}

/// The report of a new multiplex onto its message (post_discord), edited
/// in; as a message of its own when that one did not go or the whole would
/// be too long. `base`: the public address of this server, for the link to
/// the recording.
pub fn discord_report(hook: &Hook, base: Option<&str>, ev: &ChangeEvent, posted: DiscordMsg) {
    let Some(report) = ev.report.as_ref() else { return };
    if !webhook_ok(hook.url) {
        return;
    }
    let lines = report_lines(report, base, hook.words).join("\n");
    let head = discord_header(hook.station, ev);
    let webhook = hook.url.to_string();
    std::thread::spawn(move || {
        // (a report of a few seconds may come while its message is on its way)
        for _ in 0..30 {
            if posted.lock().done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        let last = posted.lock().last.clone();
        let sent = match last {
            Some((id, text)) if text.len() + lines.len() < 1900 => discord_send(
                ureq::patch(&webhook_url(&webhook, &format!("/messages/{id}"), "")),
                serde_json::json!({"content": format!("{text}{lines}"), "allowed_mentions": {"parse": []}}),
            ),
            _ => discord_send(
                ureq::post(&webhook_url(&webhook, "", "")),
                serde_json::json!({"username": "MagicDAB", "content": format!("{head}\n{lines}"), "allowed_mentions": {"parse": []}}),
            ),
        };
        if let Err(e) = sent {
            log::warn!("Discord webhook failed: {e}");
        }
    });
}

/// The flag of an ISO country code (regional indicator letters).
fn flag(iso: &str) -> String {
    iso.chars()
        .filter(char::is_ascii_alphabetic)
        .filter_map(|c| char::from_u32(0x1F1E6 + (c.to_ascii_uppercase() as u32 - 'A' as u32)))
        .collect()
}

/// A report in a few lines: the signal, then the transmitters, then the
/// recording (a link that plays it, the web's ?dxrec=).
fn report_lines(r: &Report, base: Option<&str>, w: &Words) -> Vec<String> {
    let mut head = format!("📶 {} {:.1} dB, max {:.1} dB {} {} s", w.snr_mean, r.snr_mean, r.snr_max, w.over, r.seconds);
    match r.ended.as_str() {
        "lost" => head.push_str(&format!(", {}", w.then_lost)),
        "retuned" => head.push_str(&format!(", {}", w.then_retuned)),
        _ => {}
    }
    if r.fib_errors >= 0.005 {
        head.push_str(&format!(", {} {:.0}%", w.fic_errors, r.fib_errors * 100.0));
    }
    if let Some(c) = &r.country {
        head.push_str(&format!(", {} {c}", flag(c)));
    }
    let mut lines = vec![head];
    if r.transmitters.is_empty() {
        lines.push(format!("📡 TII: {}", w.tii_none));
    }
    const SHOWN: usize = 10;
    for t in r.transmitters.iter().take(SHOWN) {
        let mut l = format!("📡 TII {}", t.code);
        match &t.location {
            Some(loc) => l.push_str(&format!(", {}{loc}", t.country.as_deref().map(|c| format!("{} ", flag(c))).unwrap_or_default())),
            None => l.push_str(&format!(", {}", w.not_in_db)),
        }
        if let (Some(d), Some(a)) = (t.distance, t.azimuth) {
            l.push_str(&format!(", {d:.0} km, {a:.0}°"));
        }
        if let Some(p) = t.power_kw.filter(|p| *p > 0.0) {
            l.push_str(&format!(", {p} kW"));
        }
        // (its own signal from its TII carriers; older reports: the multiplex' SNR
        // plus its TII level, which gives a transmitter without TII to the strongest code)
        l.push_str(&format!(", ≈{:.1} dB", t.snr.unwrap_or(r.snr_mean + t.level)));
        lines.push(l);
    }
    if r.transmitters.len() > SHOWN {
        lines.push(format!("📡 … {} {} {}", w.and_more, r.transmitters.len() - SHOWN, w.more));
    }
    lines.extend(recording_line(r.recording.as_deref(), base, w));
    lines
}

/// The line of a DX recording: a link that plays it (the web's ?dxrec=).
fn recording_line(name: Option<&str>, base: Option<&str>, w: &Words) -> Option<String> {
    match (name?, base) {
        // (in <>: Discord shows no preview of it)
        (n, Some(b)) => Some(format!("🎙 {}: <{}/?dxrec={n}>", w.recording, b.trim_end_matches('/'))),
        (n, None) => Some(format!("🎙 {}: {n}", w.recording)),
    }
}

/// The applications known, with the new ones heard now after them (one not
/// heard now stays: see the comparison).
fn with_new_apps(known: &[String], heard: &[String]) -> Vec<String> {
    let mut apps = known.to_vec();
    apps.extend(heard.iter().filter(|a| !known.contains(a)).cloned());
    apps
}

#[cfg(test)]
mod tests {
    use super::*;
    use magicdab_dab::ensemble::{Component, Label, Service, Subchannel};
    use magicdab_dab::puncture::Protection;

    fn ensemble(services: u32) -> Ensemble {
        let mut e = Ensemble {
            eid: Some(0x6A1E),
            ecc: Some(0xE2),
            label: Some(Label { text: "MUX A".into(), short: "MXA".into() }),
            ..Default::default()
        };
        for i in 0..services {
            let id = i as u8 + 1;
            e.subchannels.insert(
                id,
                Subchannel {
                    id,
                    start: i as u16 * 48,
                    size: 48,
                    protection: Protection::Eep { option: 0, level: 1 },
                    bitrate: 48,
                    protection_label: "EEP 2-A".into(),
                    code_rate: String::new(),
                    fec_scheme: 0,
                },
            );
            let component = Component {
                tmid: 0,
                ctype: 63,
                subch_id: Some(id),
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
            let sid = 0x7C40 + i;
            e.services.insert(
                sid,
                Service {
                    sid,
                    label: Some(Label { text: format!("S-{i}"), short: String::new() }),
                    components: vec![component],
                    ..Default::default()
                },
            );
        }
        e
    }

    fn tracker() -> (ChangeTracker, PathBuf) {
        let dir = std::env::temp_dir().join(format!("magicdab-changes-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut t = ChangeTracker::load(&dir);
        // (not a new installation learning the band)
        t.fresh_until = None;
        (t, dir)
    }

    /// The structure waiting for confirmation as if it had lasted long enough.
    fn age(t: &mut ChangeTracker) {
        for (_, since) in t.pending_structure.values_mut() {
            *since -= STRUCTURE_CONFIRM;
        }
    }

    #[test]
    fn a_slideshow_not_heard_on_a_weak_multiplex_is_no_change() {
        let (mut t, dir) = tracker();
        let mute = crate::config::NotifyMute::default();
        let mut sls = ensemble(4);
        let sls_app =
            magicdab_dab::ensemble::UserApp { ua_type: 0x002, xpad_app_type: Some(12), dscty: None, dg_flag: false, data: Vec::new() };
        sls.services.get_mut(&0x7C40).unwrap().components[0].user_apps = vec![sls_app.clone()];
        t.observe("12A", &sls, true, &[], &mute);
        // a long observation without its FIG 0/13, then with it again: nothing to report
        let without = ensemble(4);
        assert!(t.observe("12A", &without, true, &[], &mute).is_none());
        assert!(t.observe("12A", &sls, true, &[], &mute).is_none());
        // a new application is news
        let mut more = sls.clone();
        let spi = magicdab_dab::ensemble::UserApp { ua_type: 0x007, xpad_app_type: None, dscty: None, dg_flag: false, data: Vec::new() };
        more.services.get_mut(&0x7C40).unwrap().components[0].user_apps = vec![sls_app, spi];
        let ev = t.observe("12A", &more, true, &[], &mute).expect("a new application");
        assert!(ev.changes.iter().any(|c| c.kind == "userApps"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_packet_service_waiting_for_its_sub_channel_is_no_change() {
        let (mut t, dir) = tracker();
        let mute = crate::config::NotifyMute::default();
        // the last service carries packet data (an EPG) in its sub-channel
        let mut full = ensemble(4);
        let epg = &mut full.services.get_mut(&0x7C43).unwrap().components[0];
        epg.tmid = 3;
        epg.ctype = 60;
        t.observe("11B", &full, true, &[], &mute);
        // weak signal: FIG 0/3 not here yet, the service without its sub-channel
        let mut waiting = full.clone();
        waiting.services.get_mut(&0x7C43).unwrap().components[0].subch_id = None;
        assert!(t.observe("11B", &waiting, true, &[], &mute).is_none());
        age(&mut t);
        assert!(t.observe("11B", &waiting, true, &[], &mute).is_none());
        assert!(t.observe("11B", &full, true, &[], &mute).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_packet_service_first_heard_without_its_sub_channel_learns_it() {
        let (mut t, dir) = tracker();
        let mute = crate::config::NotifyMute::default();
        let mut full = ensemble(4);
        let epg = &mut full.services.get_mut(&0x7C43).unwrap().components[0];
        epg.tmid = 3;
        epg.ctype = 60;
        // the first reception ended before FIG 0/3: the EPG without its sub-channel
        let mut waiting = full.clone();
        waiting.services.get_mut(&0x7C43).unwrap().components[0].subch_id = None;
        t.observe("11B", &waiting, true, &[], &mute);
        assert!(t.observe("11B", &full, true, &[], &mute).is_none());
        age(&mut t);
        assert!(t.observe("11B", &full, true, &[], &mute).is_none());
        let epg = &t.snapshots["11B:6A1E"].services["7C43"];
        assert_eq!((epg.bitrate, epg.protection.as_str(), epg.subch), (48, "EEP 2-A", Some(4)));
        // a real change of it afterwards is one
        let mut more = full.clone();
        more.subchannels.get_mut(&4).unwrap().bitrate = 64;
        assert!(t.observe("11B", &more, true, &[], &mute).is_none());
        age(&mut t);
        let ev = t.observe("11B", &more, true, &[], &mute).expect("a change");
        let rate = ev.changes.iter().find(|c| c.kind == "bitrate").expect("the bitrate");
        assert_eq!((rate.from.as_deref(), rate.to.as_deref()), (Some("48 kbps"), Some("64 kbps")));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A reconfiguration announced in the FIC and switched to: its changes are
    /// reported at once (not after STRUCTURE_CONFIRM), the mark first and the
    /// event at the time of the switch; one without changes seen still has its event.
    #[test]
    fn an_announced_reconfiguration_is_reported_at_once() {
        let (mut t, dir) = tracker();
        let mute = crate::config::NotifyMute::default();
        let full = ensemble(4);
        t.observe("8B", &full, true, &[], &mute);
        let mut more = full.clone();
        more.subchannels.get_mut(&4).unwrap().bitrate = 64;
        // (the first 15 s after the switch: what it took away may still be signalled)
        let at = crate::servicelist::now() - 5;
        t.reconfigured("8B", at);
        assert!(t.observe("8B", &more, true, &[], &mute).is_none());
        t.reconfigured("8B", at - 15);
        assert!(t.reconfig_pending("8B"));
        let ev = t.observe("8B", &more, true, &[], &mute).expect("at once");
        assert_eq!(ev.time, at - 15);
        assert_eq!(ev.changes[0].kind, "reconfig");
        assert!(ev.changes.iter().any(|c| c.kind == "bitrate"));
        assert!(!t.reconfig_pending("8B"));
        // (without the announcement the next one waits as before)
        let mut again = more.clone();
        again.subchannels.get_mut(&4).unwrap().bitrate = 96;
        assert!(t.observe("8B", &again, true, &[], &mute).is_none());
        // announced, nothing seen to change: the mark alone
        t.pending_structure.clear();
        t.reconfigured("8B", crate::servicelist::now() - 20);
        let ev = t.observe("8B", &more, true, &[], &mute).expect("the mark");
        assert_eq!(ev.changes.iter().map(|c| c.kind.as_str()).collect::<Vec<_>>(), ["reconfig"]);
        // (Discord has nothing to say about it alone)
        assert!(discord_lines(&ev, &PL).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_reception_begun_anew_is_no_change() {
        let (mut t, dir) = tracker();
        let mute = crate::config::NotifyMute::default();
        let full = ensemble(17);
        t.observe("12D", &full, true, &[], &mute);
        // after a resync only one service, without its sub-channel yet
        let mut part = ensemble(17);
        part.subchannels.clear();
        part.services.retain(|sid, _| *sid == 0x7C40);
        part.services.get_mut(&0x7C40).unwrap().components[0].subch_id = None;
        assert!(t.observe("12D", &part, true, &[], &mute).is_none());
        // part of the services complete, the others not here yet
        let fewer = ensemble(5);
        assert!(t.observe("12D", &fewer, true, &[], &mute).is_none());
        // all back: nothing happened, nothing is waiting
        assert!(t.observe("12D", &full, true, &[], &mute).is_none());
        assert!(t.pending_structure.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn garbled_labels_are_recognised() {
        assert!(garbled("Ð$ÿ¬Òð7'1¼q"));
        for ok in ["Radio ALFA", "AB24", "Radio Północ Zachód", "Česká Stanice", "NRK Ærøy", "Radio 100% Hits", "Rock & Pop", "Hit (Żółć)"]
        {
            assert!(!garbled(ok), "{ok}");
        }
    }

    #[test]
    fn discord_batches_survive_a_restart() {
        let (mut t, dir) = tracker();
        let ev = ChangeEvent {
            time: 0,
            channel: "12D".into(),
            eid: "E21234".into(),
            ensemble: "MUX A".into(),
            changes: vec![Change {
                kind: "serviceRemoved".into(),
                service: Some("S-16".into()),
                sid: Some("7C50".into()),
                from: None,
                to: None,
            }],
            report: None,
            recording: None,
        };
        t.defer(&ev);
        let again = ChangeTracker::load(&dir);
        assert_eq!(again.discord.pending.len(), 1);
        assert_eq!(again.discord.pending[0].1.changes.len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn another_multiplex_on_a_known_channel_is_new() {
        let (mut t, dir) = tracker();
        let mute = crate::config::NotifyMute::default();
        t.observe("12D", &ensemble(17), true, &[], &mute);
        // a foreign multiplex on the channel: other stations, another EId
        let mut foreign = ensemble(6);
        foreign.eid = Some(0x1A01);
        foreign.ecc = Some(0xE1);
        for (sid, s) in std::mem::take(&mut foreign.services) {
            foreign.services.insert(sid + 0x1000, Service { sid: sid + 0x1000, ..s });
        }
        let ev = t.observe("12D", &foreign, true, &[], &mute).expect("reported at once");
        assert_eq!(ev.changes.len(), 1);
        assert_eq!(ev.changes[0].kind, "ensembleNew");
        // the local one is still known as it was
        assert!(t.observe("12D", &ensemble(17), true, &[], &mute).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_new_eid_with_a_few_stations_of_the_old_one_is_another_multiplex() {
        let (mut t, dir) = tracker();
        let mute = crate::config::NotifyMute::default();
        t.observe("5D", &ensemble(9), true, &[], &mute);
        // two of its nine stations under another EId: not that one renumbered
        let mut other = ensemble(2);
        other.eid = Some(0x6A1F);
        let ev = t.observe("5D", &other, true, &[], &mute).expect("reported at once");
        assert_eq!(ev.changes.iter().map(|c| c.kind.as_str()).collect::<Vec<_>>(), vec!["ensembleNew"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_new_eid_with_the_national_stations_and_another_regional_one_is_another_multiplex() {
        let (mut t, dir) = tracker();
        let mute = crate::config::NotifyMute::default();
        t.observe("11A", &ensemble(9), true, &[], &mute);
        // eight of the nine, the ninth another one (a regional multiplex of the
        // same broadcaster next door): not that one renumbered
        let mut other = ensemble(9);
        other.eid = Some(0x6A1F);
        let mut regional = other.services.remove(&0x7C48).unwrap();
        regional.sid = 0x7C99;
        other.services.insert(0x7C99, regional);
        let ev = t.observe("11A", &other, true, &[], &mute).expect("reported at once");
        assert_eq!(ev.changes.iter().map(|c| c.kind.as_str()).collect::<Vec<_>>(), vec!["ensembleNew"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_new_eid_with_a_new_structure_is_reported_with_it() {
        let (mut t, dir) = tracker();
        let mute = crate::config::NotifyMute::default();
        t.observe("12D", &ensemble(17), true, &[], &mute);
        let mut other = ensemble(16);
        other.eid = Some(0x6A1F);
        // (waits: and the EId change with it)
        assert!(t.observe("12D", &other, true, &[], &mute).is_none());
        assert!(t.observe("12D", &other, true, &[], &mute).is_none());
        age(&mut t);
        let ev = t.observe("12D", &other, true, &[], &mute).expect("reported once it lasted");
        assert!(ev.changes.iter().any(|c| c.kind == "ensembleId" && c.from.as_deref() == Some("6A1E") && c.to.as_deref() == Some("6A1F")));
        assert!(ev.changes.iter().any(|c| c.kind == "serviceRemoved"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_change_that_lasts_is_reported_once_in_few_lines() {
        let (mut t, dir) = tracker();
        let mute = crate::config::NotifyMute::default();
        t.observe("12D", &ensemble(17), true, &[], &mute);
        let mut changed = ensemble(16);
        changed.subchannels.get_mut(&1).unwrap().bitrate = 64;
        assert!(t.observe("12D", &changed, true, &[], &mute).is_none());
        age(&mut t);
        let ev = t.observe("12D", &changed, true, &[], &mute).expect("reported once it lasted");
        assert!(ev.changes.iter().any(|c| c.kind == "serviceRemoved" && c.service.as_deref() == Some("S-16")));
        let lines = discord_lines(&ev, &PL);
        assert_eq!(lines, vec!["➖ zniknęły: **S-16**".to_string(), "🔄 **S-0**: 48 kbps → 64 kbps".to_string()]);
        // and not again
        assert!(t.observe("12D", &changed, true, &[], &mute).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn change(kind: &str, sid: Option<&str>, service: &str, from: Option<&str>, to: Option<&str>) -> Change {
        Change {
            kind: kind.into(),
            service: Some(service.into()),
            sid: sid.map(String::from),
            from: from.map(String::from),
            to: to.map(String::from),
        }
    }

    fn event(channel: &str, changes: Vec<Change>) -> ChangeEvent {
        ChangeEvent {
            time: 0,
            channel: channel.into(),
            eid: "E21234".into(),
            ensemble: "MUX A".into(),
            changes,
            report: None,
            recording: None,
        }
    }

    /// The net effect of the events of a multiplex, as Discord gets it.
    fn merged(events: Vec<Vec<Change>>) -> Vec<Change> {
        let mut b = Batch::default();
        let t0 = std::time::Instant::now();
        for ev in events {
            b.add(&event("12D", ev), t0);
        }
        b.due(t0 + DISCORD_BATCH).into_iter().flat_map(|ev| ev.changes).collect()
    }

    #[test]
    fn discord_gets_the_changes_of_a_multiplex_together_after_five_minutes() {
        let mut b = Batch::default();
        let t0 = std::time::Instant::now();
        let s = std::time::Duration::from_secs;
        b.add(
            &event(
                "12D",
                vec![
                    change("label", Some("7C41"), "B", Some("A"), Some("B")),
                    change("serviceAdded", Some("7C45"), "New", None, Some("DAB+ 48 kbps EEP 2-A")),
                    change("bitrate", Some("7C42"), "S-2", Some("48 kbps"), Some("64 kbps")),
                ],
            ),
            t0,
        );
        assert!(b.due(t0 + s(299)).is_empty());
        // another multiplex waits on its own
        b.add(&event("5A", vec![change("ensembleLabel", None, "", Some("X"), Some("Y"))]), t0 + s(100));
        b.add(
            &event(
                "12D",
                vec![
                    change("label", Some("7C41"), "C", Some("B"), Some("C")),
                    change("serviceRemoved", Some("7C45"), "New", Some("DAB+ 48 kbps EEP 2-A"), None),
                    change("bitrate", Some("7C42"), "S-2", Some("64 kbps"), Some("48 kbps")),
                    change("pty", Some("7C43"), "S-3", Some("-"), Some("Pop Music")),
                ],
            ),
            t0 + s(60),
        );
        let due = b.due(t0 + s(300));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].channel, "12D");
        // the name A→B→C is A→C, the station added and removed never was, the
        // bitrate that went back did not change
        assert_eq!(discord_lines(&due[0], &PL), vec!["🔄 **C**: nazwa „A” → „C”".to_string(), "🔄 **S-3**: PTY - → Pop Music".to_string()]);
        assert!(b.due(t0 + s(399)).is_empty());
        assert_eq!(b.due(t0 + s(400)).len(), 1);
        assert!(b.pending.is_empty());
    }

    #[test]
    fn a_station_back_under_a_name_it_had_is_no_news() {
        let (mut t, dir) = tracker();
        let mute = crate::config::NotifyMute::default();
        let named = |name: &str| {
            let mut e = ensemble(3);
            e.services.get_mut(&0x7C41).unwrap().label = Some(Label { text: name.into(), short: name.into() });
            e
        };
        // (a name is told once it has lasted LABEL_CONFIRM)
        let rename = |t: &mut ChangeTracker, name: &str| {
            assert!(t.observe("12A", &named(name), true, &[], &mute).is_none());
            for (_, _, since) in t.pending_labels.values_mut() {
                *since -= LABEL_CONFIRM;
            }
            t.observe("12A", &named(name), true, &[], &mute)
        };
        t.observe("12A", &named("Day"), true, &[], &mute);
        let ev = rename(&mut t, "Night").expect("a new name is news");
        assert_eq!(ev.changes.iter().map(|c| c.kind.as_str()).collect::<Vec<_>>(), vec!["label", "shortLabel"]);
        // the time-shared slot every day: back and forth without a word
        assert!(rename(&mut t, "Day").is_none());
        assert!(rename(&mut t, "Night").is_none());
        // a name never seen is news again
        assert!(rename(&mut t, "Other").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn what_went_and_came_back_as_it_was_never_left() {
        let gone = || change("serviceRemoved", Some("7C45"), "X", Some("DAB+ 48 kbps EEP 2-A"), None);
        let back = |name: &str, what: &str| change("serviceAdded", Some("7C45"), name, None, Some(what));
        assert!(merged(vec![vec![gone()], vec![back("X", "DAB+ 48 kbps EEP 2-A")]]).is_empty());
        // back with other parameters: both are told
        assert_eq!(merged(vec![vec![gone()], vec![back("X", "DAB+ 64 kbps EEP 2-A")]]).len(), 2);
        // back under another name: renamed
        let renamed = merged(vec![vec![gone()], vec![back("Y", "DAB+ 48 kbps EEP 2-A")]]);
        assert_eq!(renamed.len(), 1);
        assert_eq!((renamed[0].kind.as_str(), renamed[0].from.as_deref(), renamed[0].to.as_deref()), ("label", Some("X"), Some("Y")));
        // what happened to a station before it went does not matter
        let went = merged(vec![vec![change("bitrate", Some("7C45"), "X", Some("48 kbps"), Some("64 kbps"))], vec![gone()]]);
        assert_eq!(went.iter().map(|c| c.kind.as_str()).collect::<Vec<_>>(), vec!["serviceRemoved"]);
        // values of the ensemble: back is nothing, twice is once
        let ens = |kind: &str, from: &str, to: &str| change(kind, None, "", Some(from), Some(to));
        assert!(merged(vec![vec![ens("ensembleLabel", "A", "B")], vec![ens("ensembleLabel", "B", "A")]]).is_empty());
        let ids = merged(vec![vec![ens("ensembleId", "6A1E", "6A1F")], vec![ens("ensembleId", "6A1F", "6A28")]]);
        assert_eq!(ids.iter().map(|c| (c.from.as_deref().unwrap(), c.to.as_deref().unwrap())).collect::<Vec<_>>(), vec![("6A1E", "6A28")]);
        // sub-channels are told apart by their number
        let sub = |kind: &str, who: &str, from: Option<&str>, to: Option<&str>| change(kind, None, who, from, to);
        let subs = merged(vec![
            vec![
                sub("subchRemoved", "SubCh 3", Some("start 0, 48 CU, EEP 2-A, 48 kbps"), None),
                sub("subchChanged", "SubCh 4 (S-4)", Some("a"), Some("b")),
            ],
            vec![sub("subchAdded", "SubCh 3 (S-3)", None, Some("start 0, 48 CU, EEP 2-A, 48 kbps"))],
        ]);
        assert_eq!(subs.iter().map(|c| c.kind.as_str()).collect::<Vec<_>>(), vec!["subchChanged"]);
    }

    #[test]
    fn a_report_stays_with_its_event_after_a_restart() {
        let (mut t, dir) = tracker();
        let mute = crate::config::NotifyMute::default();
        let ev = t.observe("12D", &ensemble(5), true, &[], &mute).expect("a new multiplex");
        let report = Report {
            seconds: 60,
            snr_mean: 8.4,
            snr_max: 11.2,
            transmitters: vec![ReportTx { code: "3-1".into(), ..Default::default() }],
            ..Default::default()
        };
        let got = t.attach_report(ev.time, &ev.channel, &ev.eid, report.clone()).expect("its event");
        assert_eq!(got.report.as_ref(), Some(&report));
        // (one event again, with its changes and its report)
        let again = ChangeTracker::load(&dir);
        assert_eq!(again.recent.len(), 1);
        assert_eq!(again.recent[0].changes.len(), ev.changes.len());
        assert_eq!(again.recent[0].report.as_ref(), Some(&report));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_report_in_a_few_lines() {
        let r = Report {
            seconds: 23,
            ended: "lost".into(),
            snr_mean: 6.0,
            snr_max: 9.5,
            fib_errors: 0.02,
            country: Some("CZ".into()),
            transmitters: vec![
                ReportTx {
                    code: "5-2".into(),
                    level: 0.0,
                    location: Some("Hill A".into()),
                    country: Some("CZ".into()),
                    distance: Some(123.4),
                    azimuth: Some(250.0),
                    power_kw: Some(5.0),
                    snr: Some(4.2),
                },
                ReportTx { code: "7-1".into(), level: -6.0, ..Default::default() },
            ],
            recording: Some("2026-01-02_030405_12C_1234.eti".into()),
        };
        let l = report_lines(&r, Some("https://rx.example.org/"), &PL);
        assert_eq!(l[0], "📶 SNR śr. 6.0 dB, max 9.5 dB przez 23 s, potem zanik, błędy FIC 2%, 🇨🇿 CZ");
        assert_eq!(l[1], "📡 TII 5-2, 🇨🇿 Hill A, 123 km, 250°, 5 kW, ≈4.2 dB");
        assert_eq!(l[2], "📡 TII 7-1, nie ma w bazie, ≈0.0 dB");
        assert_eq!(l[3], "🎙 nagranie: <https://rx.example.org/?dxrec=2026-01-02_030405_12C_1234.eti>");
        assert_eq!(l.len(), 4);
    }

    #[test]
    fn si_changes_of_the_stations_of_the_multiplex_are_reported_once_confirmed() {
        let (mut t, dir) = tracker();
        let ens = ensemble(2);
        let sid = *ens.services.keys().next().unwrap();
        let si = |name: &str| {
            let s = magicdab_dab::spi::ServiceInfo { medium_name: Some(name.into()), ..Default::default() };
            crate::sichanges::fields_of(&s)
        };
        let mute = crate::config::NotifyMute::default();
        // learnt, then a new name twice (half a minute apart: not in a test, so
        // the confirmation time is checked by sichanges.rs)
        assert!(t.observe_si("8C", &ens, vec![(0xE2, sid, si("Radio A"))], vec![], vec![], &mute).is_none());
        assert!(t.observe_si("8C", &ens, vec![(0xE2, sid, si("Radio B"))], vec![], vec![], &mute).is_none());
        // a station of another multiplex in the same document: not this one's
        assert!(t.observe_si("8C", &ens, vec![(0xE2, 0x7777, si("Other"))], vec![], vec![], &mute).is_none());
        // new pictures of two logos in one batch: one line
        let mut into = Vec::new();
        merge(&mut into, change("siLogoImage", Some("4A91"), "Radio A", None, Some("600×600")));
        merge(&mut into, change("siLogoImage", Some("4A91"), "Radio A", None, Some("32×32")));
        assert_eq!(discord_lines(&event("8C", into), &PL), vec!["🔄 **Radio A**: SI nowe logo 32×32, 600×600"]);
        let ev = event("8C", vec![change("siMediumName", Some("4A91"), "Radio A", Some("Radio A"), Some("Radio B"))]);
        let lines = discord_lines(&ev, &PL);
        assert_eq!(lines, vec!["🔄 **Radio A**: SI nazwa „Radio A” → „Radio B”"]);
        let ev = event("8C", vec![change("siGenres", Some("4A91"), "Radio A", Some("3.6.4.1"), Some("3.6.4.14, Jazz"))]);
        assert_eq!(discord_lines(&ev, &PL), vec!["🔄 **Radio A**: SI gatunki: Pop → Rock, Jazz"]);
        let ev = event("8C", vec![change("siDescription", Some("4A91"), "Radio A", Some("x"), Some(&"a".repeat(300)))]);
        assert!(discord_lines(&ev, &PL)[0].ends_with("…”"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn webhooks_kept_by_their_place_new_ones_by_their_address() {
        use crate::config::Webhook;
        use serde_json::json;
        let a = "https://discord.com/api/webhooks/1/a";
        let b = "https://discord.com/api/webhooks/2/b";
        let saved = vec![Webhook { url: a.into(), lang: None }, Webhook { url: b.into(), lang: Some("pl".into()) }];
        // the first removed, the second kept in another language, a new one
        let (list, invalid) = webhooks_from(
            &[json!({"id": 1, "url": "", "lang": "nl"}), json!({"url": "https://discord.com/api/webhooks/3/c ", "lang": "xx"})],
            &saved,
        );
        assert!(!invalid);
        assert_eq!(
            list,
            vec![
                Webhook { url: b.into(), lang: Some("nl".into()) },
                Webhook { url: "https://discord.com/api/webhooks/3/c".into(), lang: None }
            ]
        );
        // no webhook: the saved one stays, a new one is left out; the same channel once; at most MAX_WEBHOOKS
        let (list, invalid) =
            webhooks_from(&[json!({"id": 0, "url": "http://x.example"}), json!({"url": "https://x.example"}), json!({"url": a})], &saved);
        assert_eq!((list.len(), invalid), (1, true));
        let many: Vec<_> = (0..9).map(|i| json!({"url": format!("https://discord.com/api/webhooks/{i}/x")})).collect();
        assert_eq!(webhooks_from(&many, &[]).0.len(), MAX_WEBHOOKS);
    }

    #[test]
    fn only_discord_webhooks_get_reports() {
        assert!(webhook_ok("https://discord.com/api/webhooks/1/abc"));
        assert!(webhook_ok("https://discordapp.com/api/webhooks/1/abc?thread_id=2"));
        assert!(!webhook_ok("http://discord.com/api/webhooks/1/abc"));
        assert!(!webhook_ok("https://discord.com.evil.example/api/webhooks/1/abc"));
        assert!(!webhook_ok("https://192.168.1.1/api/webhooks/1/abc"));
        assert!(!webhook_ok("https://discord.com/other"));
    }

    #[test]
    fn text_from_the_air_is_no_markdown() {
        assert_eq!(md("[a](http://a.example)"), "\\[a\\]\\(http\\://a.example\\)");
        assert_eq!(md("Radio 1"), "Radio 1");
    }

    #[test]
    fn messages_in_the_chosen_language() {
        let ev = ChangeEvent {
            time: 0,
            channel: "12C".into(),
            eid: "C1C1".into(),
            ensemble: "MUX A".into(),
            changes: vec![
                Change { kind: "test".into(), service: None, sid: None, from: None, to: None },
                Change { kind: "label".into(), service: Some("Radio A".into()), sid: None, from: Some("A".into()), to: Some("B".into()) },
            ],
            report: None,
            recording: None,
        };
        assert_eq!(discord_lines(&ev, Words::of(Some("en"))), vec!["🔔 webhook test, it works", "🔄 **Radio A**: name “A” → “B”"]);
        assert_eq!(discord_lines(&ev, Words::of(Some("de")))[1], "🔄 **Radio A**: Name „A“ → „B“");
        assert_eq!(discord_lines(&ev, Words::of(Some("nl")))[1], "🔄 **Radio A**: naam ‘A’ → ‘B’");
        assert_eq!(discord_lines(&ev, Words::of(Some("fr")))[1], "🔄 **Radio A**: nom « A » → « B »");
        assert_eq!(discord_lines(&ev, Words::of(Some("pl")))[1], "🔄 **Radio A**: nazwa „A” → „B”");
        // (none chosen: English)
        assert_eq!(discord_lines(&ev, Words::of(None))[1], "🔄 **Radio A**: name “A” → “B”");
    }

    #[test]
    fn webhook_urls_keep_their_thread() {
        assert_eq!(webhook_url("https://x/api/webhooks/1/abc", "", "wait=true"), "https://x/api/webhooks/1/abc?wait=true");
        assert_eq!(
            webhook_url("https://x/api/webhooks/1/abc?thread_id=9", "/messages/5", ""),
            "https://x/api/webhooks/1/abc/messages/5?thread_id=9"
        );
        assert_eq!(
            webhook_url("https://x/api/webhooks/1/abc?thread_id=9", "", "wait=true"),
            "https://x/api/webhooks/1/abc?thread_id=9&wait=true"
        );
    }
}
