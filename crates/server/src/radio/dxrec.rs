//! DX recordings (dxrec.rs) on the radio thread: a multiplex heard on a
//! channel for the first time (changes.rs: ensembleNew, ensembleId), and
//! with its own switch one a scan hears from afar, is
//! recorded from the main receiver for up to a few minutes, also while
//! listeners listen, with its TII, spectrum and signal (the spectrum is
//! computed meanwhile); the background scan stays on it meanwhile (radio.rs:
//! ScanPhase::Hold) and a listener who turns the sound on still takes the
//! tuner back (the recording so far is kept). Admins see the recordings,
//! delete them, and load .eti files of their own; anyone with the link of
//! one (the report of a new multiplex) plays it back on a side receiver of
//! its own (slots.rs: Kind::Playback) and moves through it, uploads only
//! the admins.

use super::slots::Kind;
use super::*;
use crate::dxrec::{self as store, Meta, MetaService, SideKind, Writer, FRAMES_PER_MINUTE};
use magicdab_dab::eti::ETI_FRAME;

/// A recording ends after this long without synchronisation.
const NO_SYNC: Duration = Duration::from_secs(30);
/// Playbacks at once (a receiver each: no OFDM, a few % of a core).
const MAX_PLAYBACKS: usize = 4;
/// A listener starts a playback at most this often (each one is a receiver).
const PLAY_EVERY: Duration = Duration::from_secs(2);
/// The signal goes into a recording this often.
const SIGNAL_EVERY: Duration = Duration::from_secs(1);
/// A multiplex from afar is recorded again from the same transmitter after
/// this (a scan going round the band in an opening would record it each time).
const FAR_AGAIN: Duration = Duration::from_secs(24 * 3600);

pub struct State {
    active: Option<Active>,
    /// When the admins get the list next (the writer finishes a file a
    /// moment after a recording ends).
    list_due: Option<Instant>,
    last_progress: Instant,
    last_prune: Instant,
    /// When each client last started a playback.
    played: HashMap<u64, Instant>,
}

struct Active {
    writer: Writer,
    /// Frames to record.
    limit: u64,
    channel: String,
    last_sync: Instant,
    /// For the means while recording: SNR and FIB error ratio sums, samples.
    snr_sum: f32,
    fib_sum: f32,
    samples: u32,
    tii: Vec<String>,
    last_signal: Option<Instant>,
}

impl State {
    pub fn new() -> Self {
        State { active: None, list_due: None, last_progress: Instant::now(), last_prune: Instant::now(), played: HashMap::new() }
    }
}

impl Radio {
    fn dxrec_dir(&self) -> PathBuf {
        self.data_dir.join(store::DIR)
    }

    /// From observe_changes: a multiplex heard on this channel for the first
    /// time (or another one than before), a new station in one, another
    /// line-up (stations gone, sub-channels, bitrates, codecs, protection) is
    /// recorded; the file recording it (one running on the channel already
    /// counts).
    pub(super) fn dxrec_on_changes(&mut self, ev: &changes::ChangeEvent) -> Option<String> {
        let reason = dxrec_reason(ev)?;
        if !self.settings.dx_record.enabled {
            return None;
        }
        match self.dxrec_start(reason, None, None) {
            Ok(()) => self.dxrec_file(&ev.channel),
            Err(e) => {
                log::info!("no DX recording of {} on {} ({reason}): {e}", ev.ensemble.trim(), ev.channel);
                self.dxrec_file(&ev.channel)
            }
        }
    }

    /// From a band or DX scan, done with a channel: its multiplex is recorded
    /// when it comes from farther than the setting (its nearest transmitter
    /// heard by TII, `heard`, else its nearest one known), unless it was from
    /// that transmitter within FAR_AGAIN. True when it started.
    pub(super) fn dxrec_far(&mut self, heard: &[(u8, u8)]) -> bool {
        let cfg = &self.settings.dx_record;
        // (a virtual channel: nothing there comes from anywhere)
        if !cfg.far || self.dxrec.active.is_some() || self.channel.as_deref().is_some_and(is_virtual) {
            return false;
        }
        let (Some(loc), Some(eid), Some(channel)) = (self.settings.location.as_ref(), self.ensemble.eid, self.channel.clone()) else {
            return false;
        };
        let Some((km, tx)) = self.txdb.reception_km(eid, self.ensemble.ecc, self.frequency, heard, loc.lat, loc.lon) else {
            return false;
        };
        if km < cfg.far_km as f64 {
            return false;
        }
        let label = self.ensemble.label.as_ref().map(|l| l.text.trim().to_string()).unwrap_or_default();
        let code = tx.map(|(m, s)| format!("{m}-{s}"));
        let from = match &code {
            Some(c) => format!("{km:.0} km, TII {c}"),
            None => format!("at least {km:.0} km, no TII"),
        };
        // (recorded already: from that transmitter, or at all when none was heard)
        let (since, eid_s) = (now() - FAR_AGAIN.as_secs() as i64, format!("{eid:04X}"));
        let again = store::metas(&self.dxrec_dir())
            .iter()
            .any(|m| m.time >= since && m.channel == channel && m.eid == eid_s && code.as_ref().is_none_or(|c| m.tii.contains(c)));
        if again {
            log::debug!("scan: {label} on {channel} ({from}) was recorded within a day");
            return false;
        }
        match self.dxrec_start("far", None, Some(km)) {
            Ok(()) => {
                log::info!("scan: {label} on {channel} comes from afar ({from}): recorded");
                true
            }
            Err(e) => {
                log::info!("no DX recording of {label} on {channel} ({from}): {e}");
                false
            }
        }
    }

    /// Starts recording the multiplex of the main receiver, for `seconds` or
    /// the length of the settings; `km`: how far it comes from (far).
    pub(super) fn dxrec_start(&mut self, reason: &str, seconds: Option<u32>, km: Option<f64>) -> Result<(), String> {
        if self.dxrec.active.is_some() {
            return Err("one is being recorded already".into());
        }
        let Some(channel) = self.channel.clone() else { return Err("no channel".into()) };
        let Some(eid) = self.ensemble.eid else { return Err("no ensemble identified".into()) };
        let dir = self.dxrec_dir();
        let cfg = &self.settings.dx_record;
        // room for this one under the cap (a recording of the full length)
        let limit = match seconds {
            Some(s) => (s as u64 * FRAMES_PER_MINUTE).div_ceil(60),
            None => cfg.minutes.max(1) as u64 * FRAMES_PER_MINUTE,
        };
        let expected = limit * ETI_FRAME as u64;
        let max = (cfg.max_mb as u64 * 1024 * 1024).saturating_sub(expected);
        for name in store::enforce_cap(&dir, max, None) {
            log::info!("DX recording {name} removed: the folder is kept under {} MB", cfg.max_mb);
        }
        let ens = &self.ensemble;
        let services = ens
            .services
            .values()
            .map(|s| {
                let sc = s.primary().and_then(|c| c.subch_id).and_then(|id| ens.subchannels.get(&id));
                let codec = match s.primary() {
                    Some(c) if c.tmid == 0 && c.ctype == 63 => "DAB+",
                    Some(c) if c.tmid == 0 => "DAB",
                    _ => "data",
                };
                MetaService {
                    sid: format!("{:04X}", s.sid),
                    label: s.label.as_ref().map(|l| l.text.trim().to_string()).unwrap_or_default(),
                    bitrate: sc.map_or(0, |x| x.bitrate),
                    codec: codec.into(),
                }
            })
            .collect();
        let tii: Vec<String> = self.tii_codes.iter().map(|c| format!("{}-{}", c.main, c.sub)).collect();
        let meta = Meta {
            time: now(),
            channel: channel.clone(),
            frequency: view::khz(self.frequency),
            ecc: format!("{:02X}", ens.ecc.unwrap_or(0)),
            eid: format!("{eid:04X}"),
            label: ens.label.as_ref().map(|l| l.text.trim().to_string()).unwrap_or_default(),
            services,
            snr: self.signal.snr,
            tii: tii.clone(),
            reason: reason.to_string(),
            distance: km.map(|d| d.round() as f32),
            device: self.device.status().name,
            ..Default::default()
        };
        let writer = Writer::start(&dir, meta).map_err(|e| e.to_string())?;
        log::info!(
            "DX recording of {} ({}, {}) started: {} (up to {} s, {reason})",
            writer.meta.label,
            writer.meta.eid,
            channel,
            writer.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            limit * 60 / FRAMES_PER_MINUTE
        );
        self.rx.send(RxCommand::RecordEti(true));
        self.dxrec.active = Some(Active {
            writer,
            limit,
            channel,
            last_sync: Instant::now(),
            snr_sum: 0.0,
            fib_sum: 0.0,
            samples: 0,
            tii,
            last_signal: None,
        });
        // (a band scan waits for it: the pages say so, with the time left)
        if self.scan.is_some() {
            self.broadcast_state();
        }
        // (the receiver computes the spectrum for it)
        self.update_decoding();
        self.dxrec_broadcast(false);
        Ok(())
    }

    /// Ends the recording; `ended` says how (complete, retuned, noSync,
    /// stopped, error).
    pub(super) fn dxrec_stop(&mut self, ended: &str) {
        let Some(a) = self.dxrec.active.take() else { return };
        self.rx.send(RxCommand::RecordEti(false));
        let mut writer = a.writer;
        if a.samples > 0 {
            writer.meta.snr_mean = a.snr_sum / a.samples as f32;
            writer.meta.fib_error_rate = a.fib_sum / a.samples as f32;
        }
        writer.meta.tii = a.tii;
        let dropped = writer.dropped;
        let name = writer.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let meta = writer.finish(ended);
        log::info!(
            "DX recording {name} ended ({ended}): {:.0} s, {:.1} MB{}",
            meta.duration,
            meta.size as f64 / 1e6,
            if dropped > 0 { format!(", {dropped} frames lost (disk too slow)") } else { String::new() }
        );
        self.dxrec.list_due = Some(Instant::now() + Duration::from_millis(1500));
        self.update_decoding();
        self.dxrec_broadcast(false);
    }

    /// A recording runs (the receiver computes the spectrum for it).
    pub(super) fn dxrec_recording(&self) -> bool {
        self.dxrec.active.is_some()
    }

    /// What the main receiver heard beside the frames (rx.rs).
    pub(super) fn dxrec_side(&mut self, kind: SideKind, bytes: Vec<u8>) {
        if let Some(a) = self.dxrec.active.as_mut() {
            a.writer.side(kind, bytes);
        }
    }

    pub(super) fn dxrec_spectrum(&mut self, h: Value, payload: Vec<u8>) {
        if let Some(a) = self.dxrec.active.as_mut() {
            a.writer.spectrum(h, payload);
        }
    }

    /// The signal message of the main receiver, once a second.
    pub(super) fn dxrec_signal(&mut self, v: &Value) {
        let Some(a) = self.dxrec.active.as_mut() else { return };
        if a.last_signal.is_some_and(|t| t.elapsed() < SIGNAL_EVERY) {
            return;
        }
        a.last_signal = Some(Instant::now());
        a.writer.side(SideKind::Signal, serde_json::to_vec(v).unwrap_or_default());
    }

    /// A frame of the main receiver (RxEvent::Eti).
    pub(super) fn dxrec_on_frame(&mut self, frame: Vec<u8>) {
        let Some(a) = self.dxrec.active.as_mut() else { return };
        a.writer.push(frame);
        if a.writer.frames >= a.limit {
            self.dxrec_stop("complete");
        } else if a.writer.failed() {
            self.dxrec_stop("error");
        }
    }

    /// The band scan stays on the channel of a recording or of the report
    /// of a new multiplex (radio/newmux.rs).
    pub(super) fn holds_scan(&self) -> bool {
        self.dxrec.active.as_ref().is_some_and(|a| self.channel.as_deref() == Some(a.channel.as_str())) || self.newmux_holds_scan()
    }

    /// Seconds the recording that holds the band scan still takes.
    pub(super) fn dxrec_remaining(&self) -> Option<u64> {
        let a = self.dxrec.active.as_ref().filter(|a| self.channel.as_deref() == Some(a.channel.as_str()))?;
        Some(a.limit.saturating_sub(a.writer.frames) * 60 / store::FRAMES_PER_MINUTE)
    }

    /// The file being recorded on `channel`.
    pub(super) fn dxrec_file(&self, channel: &str) -> Option<String> {
        let a = self.dxrec.active.as_ref().filter(|a| a.channel == channel)?;
        a.writer.path.file_name().map(|n| n.to_string_lossy().to_string())
    }

    /// From the tick: a retune or no synchronisation ends the recording,
    /// the admins see its progress; the list when due; old uploads go.
    pub(super) fn dxrec_tick(&mut self) {
        if let Some(a) = self.dxrec.active.as_mut() {
            if self.channel.as_deref() != Some(a.channel.as_str()) {
                self.dxrec_stop("retuned");
            } else {
                if self.signal.synced {
                    a.last_sync = Instant::now();
                    a.snr_sum += self.signal.snr;
                    a.fib_sum += self.signal.fib_error_rate;
                    a.samples += 1;
                }
                for c in &self.tii_codes {
                    let code = format!("{}-{}", c.main, c.sub);
                    if !a.tii.contains(&code) {
                        a.tii.push(code);
                    }
                }
                if a.last_sync.elapsed() > NO_SYNC {
                    self.dxrec_stop("noSync");
                } else if self.dxrec.last_progress.elapsed() > Duration::from_secs(2) {
                    self.dxrec.last_progress = Instant::now();
                    self.dxrec_broadcast(false);
                }
            }
        }
        if self.dxrec.list_due.is_some_and(|t| Instant::now() >= t) {
            self.dxrec.list_due = None;
            self.dxrec_broadcast(true);
        }
        if self.dxrec.last_prune.elapsed() > Duration::from_secs(60) {
            self.dxrec.last_prune = Instant::now();
            self.dxrec.played.retain(|_, t| t.elapsed() < PLAY_EVERY);
            let in_use = self.dxrec_in_use();
            for name in store::prune_uploads(&self.dxrec_dir(), &in_use) {
                log::info!("uploaded recording {name} removed after a day");
                self.dxrec.list_due = Some(Instant::now());
            }
        }
    }

    /// The recordings being played back.
    fn dxrec_in_use(&self) -> Vec<String> {
        self.slots.iter().filter_map(|e| e.slot.playback_name()).map(|n| n.to_string()).collect()
    }

    /// The playback a client listens to.
    fn playback_slot_of(&self, client: u64) -> Option<u32> {
        let id = self.hub.slot_of(client);
        self.slots.get(id).filter(|e| id != 0 && e.kind == Kind::Playback).map(|e| e.id)
    }

    /// What the admins see: the recording running and, with the list, the
    /// recordings of the folder.
    fn dxrec_json(&self, with_list: bool) -> Value {
        let cfg = &self.settings.dx_record;
        let active = self.dxrec.active.as_ref().map(|a| {
            json!({
                "channel": a.channel,
                "label": a.writer.meta.label,
                "eid": a.writer.meta.eid,
                "reason": a.writer.meta.reason,
                "seconds": a.writer.seconds(),
                "limit": a.limit * 60 / FRAMES_PER_MINUTE,
                "bytes": a.writer.bytes,
                "synced": self.signal.synced,
            })
        });
        let mut v = json!({
            "type": "dxrec",
            "active": active,
            "enabled": cfg.enabled,
            "minutes": cfg.minutes,
            "maxMb": cfg.max_mb,
            "far": cfg.far,
            "farKm": cfg.far_km,
            "uploadMaxMb": store::UPLOAD_MAX >> 20,
        });
        if with_list {
            let dir = self.dxrec_dir();
            v["recordings"] = json!(store::list(&dir));
            v["usedMb"] = json!(store::used(&dir) >> 20);
        }
        v
    }

    fn dxrec_broadcast(&self, with_list: bool) {
        self.hub.broadcast(text(&self.dxrec_json(with_list)), |c| c.admin);
    }

    /// The list to an admin who logged in or connected.
    pub(super) fn send_dxrec_list(&self, client: u64) {
        self.hub.send(client, text(&self.dxrec_json(true)));
    }

    /// Messages of the admins: the list, a recording of the multiplex now,
    /// its end, deleting, the setting; of anyone: a playback, a move in it,
    /// its end.
    pub(super) fn on_dxrec_message(&mut self, client: u64, msg: &Value) {
        let action = msg["action"].as_str().unwrap_or("");
        let admin = self.hub.is_admin(client);
        if !admin && !matches!(action, "play" | "seek" | "stopPlayback") {
            self.notice(client, "warning", "admin_required");
            return;
        }
        let name = msg["name"].as_str().and_then(store::safe_name);
        match action {
            "list" => self.send_dxrec_list(client),
            "record" => {
                // (the length asked for: the button of the Ensemble view)
                let seconds = msg["seconds"].as_u64().map(|s| s.clamp(5, 3600) as u32);
                if let Err(e) = self.dxrec_start("manual", seconds, None) {
                    log::info!("client {client}: no DX recording: {e}");
                    self.notice(client, "warning", "dxrec_no_start");
                }
            }
            "stopRecording" => {
                if self.dxrec.active.is_some() {
                    log::info!("client {client} ({}) stopped the DX recording", self.client_ip(client));
                    self.dxrec_stop("stopped");
                }
            }
            "delete" => {
                let Some(name) = name else { return };
                // (playing it: its receiver closes first)
                let playing: Vec<u32> = self.slots.iter().filter(|e| e.slot.playback_name() == Some(name.as_str())).map(|e| e.id).collect();
                for id in playing {
                    self.close_slot(id, "the recording was deleted", false);
                }
                match store::remove(&self.dxrec_dir().join(&name)) {
                    Ok(()) => log::info!("client {client} ({}) deleted the DX recording {name}", self.client_ip(client)),
                    Err(e) => log::warn!("cannot delete the DX recording {name}: {e}"),
                }
                self.dxrec_broadcast(true);
            }
            "play" => {
                let Some(name) = name else { return };
                // (a loaded file is the admin's own, not off the air)
                if !admin && store::is_upload(&name) {
                    self.notice(client, "warning", "admin_required");
                    return;
                }
                let sid = msg["sid"].as_u64().map(|s| s as u32);
                // the station of the recording played now: no new receiver
                if let (Some(id), Some(sid)) = (self.playback_slot_of(client), sid) {
                    if self.slots.get(id).is_some_and(|e| e.slot.playback_name() == Some(name.as_str())) {
                        self.move_client(client, id, Some(ServiceKey { sid, scids: 0 }));
                        return;
                    }
                }
                if !admin && self.dxrec.played.get(&client).is_some_and(|t| t.elapsed() < PLAY_EVERY) {
                    return;
                }
                self.dxrec.played.insert(client, Instant::now());
                self.dxrec_play(client, &name, sid);
            }
            "seek" => {
                let Some(seconds) = msg["seconds"].as_f64().filter(|s| s.is_finite()) else { return };
                if let Some(e) = self.playback_slot_of(client).and_then(|id| self.slots.get(id)) {
                    e.slot.seek(seconds);
                }
            }
            "stopPlayback" => {
                if let Some(id) = self.playback_slot_of(client) {
                    self.close_slot(id, "its listener stopped the playback", false);
                }
            }
            "settings" => {
                let cfg = &mut self.settings.dx_record;
                if let Some(on) = msg["enabled"].as_bool() {
                    cfg.enabled = on;
                    log::info!("DX recordings of new multiplexes switched {}", if on { "on" } else { "off" });
                }
                if let Some(m) = msg["minutes"].as_u64() {
                    cfg.minutes = (m as u32).clamp(1, 30);
                }
                if let Some(mb) = msg["maxMb"].as_u64() {
                    cfg.max_mb = (mb as u32).clamp(100, 100_000);
                }
                if let Some(on) = msg["far"].as_bool() {
                    cfg.far = on;
                    log::info!("DX recordings of multiplexes from afar during scans switched {}", if on { "on" } else { "off" });
                }
                if let Some(km) = msg["farKm"].as_u64() {
                    cfg.far_km = km.clamp(10, 3000) as u32;
                }
                self.settings_dirty = true;
                let s = self.settings_json();
                self.hub.broadcast(text(&s), |c| c.admin);
                self.dxrec_broadcast(false);
            }
            _ => {}
        }
    }

    /// Plays a recording back to a listener on a side receiver of its own:
    /// the station `sid`, else the first one of its ensemble (slots.rs).
    fn dxrec_play(&mut self, client: u64, name: &str, sid: Option<u32>) {
        let path = self.dxrec_dir().join(name);
        if !path.is_file() {
            self.notice(client, "warning", "dxrec_missing");
            self.dxrec_broadcast(true);
            return;
        }
        // one playback per listener
        if let Some(id) = self.playback_slot_of(client) {
            self.close_slot(id, "another recording plays", false);
        }
        if self.slots.playbacks() >= MAX_PLAYBACKS {
            self.notice(client, "warning", "dxrec_busy");
            return;
        }
        // the channel it was recorded on (the name says it too: date_time_channel_eid)
        let meta = store::read_meta(&path);
        let channel = meta
            .as_ref()
            .map(|m| m.channel.clone())
            .filter(|c| canonical_channel(c).is_some())
            .or_else(|| name.split('_').nth(2).filter(|c| canonical_channel(c).is_some()).map(|c| c.to_string()))
            .unwrap_or_else(|| "5A".into());
        let key = sid.map(|sid| ServiceKey { sid, scids: 0 });
        let id = self.slots.next_id();
        match self.open_playback_slot(&channel, id, &path) {
            Ok(slot) => {
                self.slots.open(&channel, Kind::Playback, slot);
                log::info!("client {client} ({}) plays the DX recording {name} on a receiver of its own", self.client_ip(client));
                self.move_client(client, id, key);
                if let Some(k) = key {
                    self.hub.send(client, text(&json!({"type": "select", "sid": k.sid, "scids": k.scids, "reason": "playback"})));
                }
            }
            Err(e) => {
                log::warn!("cannot play the DX recording {name}: {e}");
                self.notice(client, "error", "dxrec_missing");
            }
        }
    }
}

/// Why changes are worth a recording: a new multiplex, a new EId, a new
/// station, another line-up; not names, PTY or applications.
fn dxrec_reason(ev: &changes::ChangeEvent) -> Option<&'static str> {
    let has = |k: &str| ev.changes.iter().any(|c| c.kind == k);
    if has("ensembleNew") {
        Some("ensembleNew")
    } else if has("ensembleId") {
        Some("ensembleId")
    } else if has("serviceAdded") {
        Some("serviceAdded")
    } else if ev.changes.iter().any(|c| {
        matches!(
            c.kind.as_str(),
            "serviceRemoved" | "subchAdded" | "subchRemoved" | "subchChanged" | "capacity" | "codec" | "bitrate" | "protection"
        )
    }) {
        Some("structure")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kinds: &[&str]) -> changes::ChangeEvent {
        changes::ChangeEvent {
            time: 0,
            channel: "8C".into(),
            eid: "E21234".into(),
            ensemble: "MUX A".into(),
            changes: kinds.iter().map(|k| changes::Change { kind: (*k).into(), service: None, sid: None, from: None, to: None }).collect(),
            report: None,
            recording: None,
        }
    }

    #[test]
    fn a_new_station_or_another_line_up_is_recorded_names_are_not() {
        assert_eq!(dxrec_reason(&ev(&["ensembleNew", "serviceAdded"])), Some("ensembleNew"));
        assert_eq!(dxrec_reason(&ev(&["label", "serviceAdded"])), Some("serviceAdded"));
        assert_eq!(dxrec_reason(&ev(&["bitrate"])), Some("structure"));
        assert_eq!(dxrec_reason(&ev(&["serviceRemoved"])), Some("structure"));
        assert_eq!(dxrec_reason(&ev(&["label", "shortLabel", "pty", "userApps", "ensembleLabel"])), None);
    }
}
