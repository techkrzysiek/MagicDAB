//! The radio thread's answers to the REST API (api.rs): the same objects as
//! the web interface gets, without its `type` field.

use super::*;

/// What a caller of the API asks (its token was checked for the scope).
#[derive(Debug)]
pub enum ApiRequest {
    Status,
    Channels,
    Sources,
    SetSource {
        channel: String,
        url: String,
        who: String,
    },
    RemoveSource {
        channel: String,
        who: String,
    },
    Ensemble,
    Services {
        all: bool,
    },
    Service {
        sid: u32,
    },
    /// `channel`: a station of a side receiver (an EDI/ETI stream decoded
    /// beside the main multiplex), not of the main one.
    Slide {
        sid: u32,
        channel: Option<String>,
    },
    Logo {
        sid: u32,
    },
    Signal,
    /// Monitoring settings changed (api.rs `settings`, checked there).
    Settings {
        patch: Value,
        who: String,
    },
    /// `admin`: distances from the receiver's own position; otherwise from
    /// the one others may see (the dead zone, Settings::public_location).
    Tii {
        admin: bool,
    },
    /// The data services (SPI, slideshow, TPEG...) of a multiplex and their
    /// MOT carousels: the directory, what of it came, the last complete pass.
    /// `channel`: a side receiver's multiplex instead of the main one.
    Data {
        channel: Option<String>,
    },
    /// `admin`: a token of the admin level; below it, the channels the
    /// settings allow listeners (Settings > Access) bind the call as they
    /// bind a listener with the tuning password.
    Tune {
        channel: Option<String>,
        sid: Option<u32>,
        who: String,
        admin: bool,
    },
    Scan {
        start: bool,
        /// Its choices as sent (scan.rs ScanPlan::asked), null for none.
        plan: Value,
        who: String,
        admin: bool,
    },
    /// Every multiplex decoded, its signal, and every station's loudness and
    /// errors (monitor.rs); `history`: also the last minute's loudness.
    Monitor {
        history: bool,
    },
    /// The Android app plays without its page (Android Auto): the program's
    /// own sound output plays the station (`channel`/`sid` when given, else
    /// the main one), or stops (`play` false).
    AppPlay {
        play: bool,
        channel: Option<String>,
        sid: Option<u32>,
    },
    /// What plays, for the app's player (Android Auto's screen).
    AppNow,
}

#[derive(Clone)]
pub enum ApiReply {
    Json(u16, Value),
    Bytes(String, Arc<Vec<u8>>),
    /// A file the caller's side reads (not the radio thread).
    File(String, std::path::PathBuf),
}

fn error(code: u16, message: &str) -> ApiReply {
    ApiReply::Json(code, json!({ "error": message }))
}

fn ok(v: Value) -> ApiReply {
    ApiReply::Json(200, v)
}

/// The JSON of a message for the interface without its `type`.
/// The client of settings changed through the API (no connection: its notices go nowhere).
const API_CLIENT: u64 = u64::MAX;

fn untyped(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.remove("type");
    }
    v
}

impl Radio {
    pub(super) fn on_api(&mut self, req: ApiRequest) -> ApiReply {
        match req {
            ApiRequest::Status => ok(self.api_status()),
            ApiRequest::Channels => {
                let mapped = &self.settings.channel_maps;
                let list: Vec<Value> = self
                    .settings
                    .channels()
                    .iter()
                    .map(|(n, f)| {
                        let source = mapped.iter().find(|m| m.channel.eq_ignore_ascii_case(n)).map(|m| source_kind(&m.url));
                        json!({"name": n, "frequency": f, "source": source.unwrap_or(if self.has_tuner() { "tuner" } else { "none" })})
                    })
                    .collect();
                ok(json!(list))
            }
            ApiRequest::Sources => ok(json!(self.settings.channel_maps)),
            ApiRequest::SetSource { channel, url, who } => {
                let Some(channel) = canonical_channel(&channel).map(str::to_string) else { return error(400, "no such channel") };
                let url = url.trim().to_string();
                if etiinput::Source::parse(&url).is_none() && !url.starts_with("file:") {
                    return error(400, "the address is no edi+tcp://host:port, eti+tcp://host:port or file:// source");
                }
                let mut maps = self.settings.channel_maps.clone();
                maps.retain(|m| !m.channel.eq_ignore_ascii_case(&channel));
                maps.push(config::ChannelMap { channel: channel.clone(), url: url.clone() });
                maps.sort_by_key(|m| channel_order(&m.channel));
                self.apply_settings(0, &json!({ "channelMaps": maps }));
                // (refused by the settings: a file that is no recording)
                match self.settings.channel_maps.iter().find(|m| m.channel == channel) {
                    Some(m) if m.url == url => {
                        log::info!("API ({who}): channel {channel} from {url}");
                        ok(json!(m))
                    }
                    _ => error(400, "not taken (a file must be an IQ recording of the data folder; N1 to N19 are for streams only)"),
                }
            }
            ApiRequest::RemoveSource { channel, who } => {
                if !self.settings.channel_maps.iter().any(|m| m.channel.eq_ignore_ascii_case(&channel)) {
                    return error(404, "the channel has no source of its own");
                }
                let maps: Vec<config::ChannelMap> =
                    self.settings.channel_maps.iter().filter(|m| !m.channel.eq_ignore_ascii_case(&channel)).cloned().collect();
                self.apply_settings(0, &json!({ "channelMaps": maps }));
                log::info!("API ({who}): the source of channel {} removed", channel.to_uppercase());
                ApiReply::Json(204, Value::Null)
            }
            ApiRequest::Ensemble => {
                let m = self.ensemble_message();
                match m {
                    hub::Out::Text(t) => ok(untyped(serde_json::from_str(&t).unwrap_or_default())),
                    _ => ok(json!({})),
                }
            }
            ApiRequest::Services { all } => {
                if all {
                    // (with the logo each station has now: the car's lists address a logo
                    // by it, so one that comes later over the air is shown - Android Auto
                    // keeps the picture of an address it was given)
                    let mut v = untyped(self.service_list_json());
                    for e in v["ensembles"].as_array_mut().into_iter().flatten() {
                        let ecc = e["ecc"].as_u64().unwrap_or(0) as u8;
                        let eid = e["eid"].as_u64().map(|x| x as u16);
                        for s in e["services"].as_array_mut().into_iter().flatten() {
                            let (Some(sid), ecc) = (s["sid"].as_u64(), s["ecc"].as_u64().map_or(ecc, |x| x as u8)) else { continue };
                            let conflict = self.service_list.sid_conflict(sid as u32, ecc);
                            s["logo"] =
                                json!(self.spi.best_logo(sid as u32, ecc, s["label"].as_str(), eid, conflict).map(|(file, _)| file));
                        }
                    }
                    return ok(v);
                }
                let ch = self.channel.as_deref();
                let ens = view::ensemble(&self.ensemble, &self.labels, ch, self.frequency);
                let list: Vec<Value> =
                    ens["services"].as_array().map(|l| l.iter().map(|s| self.with_live(s.clone())).collect()).unwrap_or_default();
                ok(json!(list))
            }
            ApiRequest::Service { sid } => match self.ensemble.services.get(&sid) {
                Some(s) => {
                    let v = view::service(&self.ensemble, &self.labels, s);
                    ok(self.with_live(v))
                }
                None => error(404, "no such service on the multiplex received now"),
            },
            ApiRequest::Slide { sid, channel } => {
                let key = ServiceKey { sid, scids: 0 };
                let main = channel.as_deref().is_none_or(|c| self.channel.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(c)));
                let slide = if main {
                    self.services.get(&key).and_then(|s| s.slide.clone().or_else(|| s.vis_slide.clone()))
                } else {
                    let ch = channel.as_deref().unwrap_or("");
                    self.slots
                        .iter()
                        .find(|e| e.kind != slots::Kind::Playback && e.channel.eq_ignore_ascii_case(ch))
                        .and_then(|e| e.slot.slide(key))
                };
                match slide {
                    Some((meta, data)) => ApiReply::Bytes(meta["mime"].as_str().unwrap_or("image/jpeg").to_string(), data),
                    None => error(404, "no slide of this service (yet)"),
                }
            }
            ApiRequest::Logo { sid } => {
                let ecc = self.ensemble.services.get(&sid).and_then(|s| s.ecc).or(self.ensemble.ecc).unwrap_or(0);
                let label = self.ensemble.services.get(&sid).and_then(|s| s.label.as_ref()).map(|l| l.text.as_str());
                // (the file read by the caller's side, not here)
                match self.spi.best_logo(sid, ecc, label, self.ensemble.eid, self.service_list.sid_conflict(sid, ecc)) {
                    Some((file, mime)) => ApiReply::File(mime, self.spi.file_path(&file)),
                    None => error(404, "no logo of this service"),
                }
            }
            ApiRequest::Signal => ok(untyped(self.signal_json())),
            ApiRequest::Settings { patch, who } => {
                // (into the form apply_settings takes: whole objects of the current values)
                let mut s = patch.clone();
                if let Some(on) = patch.get("idleScan").and_then(|v| v.as_bool()) {
                    let mut i = serde_json::to_value(&self.settings.idle_scan).unwrap_or_default();
                    i["enabled"] = json!(on);
                    s["idleScan"] = i;
                }
                if let Some(st) = patch.get("streams") {
                    let mut v = serde_json::to_value(&self.settings.streams).unwrap_or_default();
                    for k in ["enabled", "max"] {
                        if let Some(x) = st.get(k) {
                            v[k] = x.clone();
                        }
                    }
                    s["streams"] = v;
                }
                log::info!("settings from the API ({who}): {patch}");
                self.apply_settings(API_CLIENT, &s);
                ok(untyped(self.api_status())["settings"].clone())
            }
            ApiRequest::Tii { admin } => ok(untyped(if admin { self.tii_json() } else { self.tii.clone() })),
            ApiRequest::Data { channel } => {
                let main = channel.as_deref().is_none_or(|c| self.channel.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(c)));
                if main {
                    return ok(self.data_progress_json());
                }
                match self.data_progress_of(channel.as_deref().unwrap_or("")) {
                    Some(v) => ok(v),
                    None => error(404, "no multiplex decoded on that channel"),
                }
            }
            ApiRequest::Tune { channel, sid, who, admin } => self.api_tune(channel, sid, &who, admin),
            ApiRequest::Monitor { history } => ok(self.api_monitor(history)),
            ApiRequest::AppPlay { play, channel, sid } => {
                if play && (channel.is_some() || sid.is_some()) {
                    if let ApiReply::Json(code, v) = self.api_tune(channel, sid, "the app (Android Auto)", true) {
                        if code >= 300 {
                            return ApiReply::Json(code, v);
                        }
                    }
                }
                if play != self.app_play {
                    log::info!("the app (Android Auto): {}", if play { "plays" } else { "stops" });
                }
                self.app_play = play;
                self.update_decoding();
                ok(self.app_now())
            }
            ApiRequest::AppNow => ok(self.app_now()),
            ApiRequest::Scan { start, plan, who, admin } => {
                if !start {
                    if self.scan.is_some() {
                        log::info!("API ({who}): scan stopped");
                        self.stop_scan();
                        self.idle_since = None;
                    }
                    return ok(json!({ "scanning": false }));
                }
                if self.fixed_channel.is_some() {
                    return error(409, "the receiver stays on its channel (--channel)");
                }
                if self.scan.is_none() {
                    // (below admin: the channels listeners may tune, Settings > Access)
                    let only = if admin { Vec::new() } else { self.settings.access.allowed_channels.clone() };
                    let plan = ScanPlan { logged: false, ..ScanPlan::asked(&plan) };
                    if !self.start_scan_with(false, plan, only) {
                        return error(503, "no receiver to scan with");
                    }
                    if let Some(s) = self.scan.as_mut() {
                        s.privileged = true;
                    }
                    log::info!("API ({who}): band scan started");
                }
                ok(json!({ "scanning": true }))
            }
        }
    }

    fn api_status(&self) -> Value {
        let mut v = untyped(self.state_json());
        v["version"] = json!(VERSION);
        v["uptime"] = json!(crate::api::uptime());
        v["stationName"] = json!(self.settings.station_name);
        v["ensemble"] = match self.ensemble.eid {
            Some(eid) => json!({
                "eid": format!("{eid:04X}"),
                "ecc": self.ensemble.ecc.map(|e| format!("{e:02X}")),
                "label": self.ensemble.label.as_ref().map(|l| l.text.clone()),
                "services": self.ensemble.services.len(),
            }),
            None => Value::Null,
        };
        v["signal"] = untyped(self.signal_json());
        // (what a monitoring program needs set to measure every station without
        // gaps: MagicDAB Monitor tells the admin what to change; no secrets)
        let st = &self.settings;
        v["settings"] = json!({
            "monitorAll": st.monitor_all,
            "backgroundPad": st.background_pad,
            "tunerLocked": st.tuner_locked,
            "lockChannel": st.lock_channel,
            "idleScan": st.idle_scan.enabled,
            "listenerMultiplex": st.listener_multiplex,
            "maxServices": st.max_services,
            "streams": { "enabled": st.streams.enabled, "max": st.streams.max },
            "rawAudio": true,
        });
        v
    }

    /// The main receiver's multiplex and those of the side receivers.
    pub(super) fn api_monitor(&self, history: bool) -> Value {
        let mut list = Vec::new();
        if let Some(ch) = self.channel.as_deref().filter(|_| self.scan.is_none()) {
            let mut v = mux_json(ch, &self.ensemble, &self.labels, &self.services, &self.monitor, history);
            v["receiver"] = json!("main");
            v["source"] = json!(match self.settings.channel_maps.iter().find(|m| m.channel.eq_ignore_ascii_case(ch)) {
                Some(m) => source_kind(&m.url),
                None => "tuner",
            });
            v["frequency"] = json!(view::khz(self.frequency));
            v["connected"] = json!(self
                .eti_input
                .as_ref()
                .map(|e| e.connected.load(std::sync::atomic::Ordering::Relaxed))
                .unwrap_or(self.device_running));
            v["signal"] = untyped(self.signal_json());
            list.push(v);
        }
        for e in self.slots.iter().filter(|e| e.kind != slots::Kind::Playback) {
            list.push(e.slot.monitor_json(&e.channel, &self.monitor, history));
        }
        json!({
            "time": chrono::Utc::now().timestamp(),
            "monitorAll": self.settings.monitor_all,
            "scanning": self.scan.is_some(),
            "multiplexes": list,
        })
    }

    /// The Monitoring view (subscribed clients): the data every 2 s, the
    /// first time with the minute before.
    pub(super) fn monitor_push(&mut self) {
        if self.monitor_pushed.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.monitor_pushed = Instant::now();
        let ids: Vec<u64> = self.hub.ids().into_iter().filter(|&id| self.hub.update(id, |c| c.subs.monitor).unwrap_or(false)).collect();
        self.monitor_told.retain(|id| ids.contains(id));
        if ids.is_empty() {
            return;
        }
        let new: Vec<u64> = ids.iter().copied().filter(|id| !self.monitor_told.contains(id)).collect();
        let mut m = self.api_monitor(!new.is_empty());
        m["type"] = json!("monitor");
        let with = text(&m);
        let without = if new.is_empty() {
            with.clone()
        } else {
            for mux in m["multiplexes"].as_array_mut().into_iter().flatten() {
                if let Some(q) = mux["quality"].as_object_mut() {
                    q.remove("history");
                }
                for s in mux["services"].as_array_mut().into_iter().flatten() {
                    if let Some(a) = s["audio"].as_object_mut() {
                        a.remove("history");
                    }
                }
            }
            text(&m)
        };
        for id in ids {
            let first = self.monitor_told.insert(id);
            self.hub.send(id, if first { with.clone() } else { without.clone() });
        }
    }

    pub(super) fn has_tuner(&self) -> bool {
        !matches!(self.settings.device, DeviceConfig::None)
    }

    /// A service of the ensemble view with what is decoded of it now: its
    /// DLS, slide, audio format and errors.
    fn with_live(&self, mut v: Value) -> Value {
        let sid = v["sid"].as_u64().unwrap_or(0) as u32;
        let key = ServiceKey { sid, scids: 0 };
        let st = self.services.get(&key);
        v["dls"] = st.and_then(|s| s.dls.as_ref()).map(|d| untyped(dls_json(key, d))).unwrap_or(Value::Null);
        v["slide"] = st
            .and_then(|s| s.slide.as_ref().or(s.vis_slide.as_ref()))
            .map(|(meta, data)| json!({"mime": meta["mime"], "contentName": meta["contentName"], "size": data.len(), "received": meta["received"], "seen": st.and_then(|s| s.slide_seen)}))
            .unwrap_or(Value::Null);
        v["format"] = st.and_then(|s| s.format.as_ref()).map(|(f, b)| untyped(format_json(key, f, *b))).unwrap_or(Value::Null);
        v["stats"] = st.and_then(|s| s.stats.as_ref()).map(|s| untyped(stats_json(key, s))).unwrap_or(Value::Null);
        v["main"] = json!(self.main_service.is_some_and(|m| m.sid == sid));
        v
    }

    /// Tunes the main receiver (`channel`) and makes `sid` its station, as a
    /// listener with the tuning password would (an admin token: as the admin).
    /// What plays: the station, its text, the multiplex, the signal, and
    /// whether the follower looks for the station elsewhere (muxfollow.rs).
    fn app_now(&self) -> Value {
        let key = self.main_service;
        let st = key.and_then(|k| self.services.get(&k));
        json!({
            "playing": self.app_play && self.speaker_on.is_some(),
            "app": self.app_play,
            "channel": self.channel,
            "eid": self.ensemble.eid,
            "ensemble": self.ensemble.label.as_ref().map(|l| l.text.trim().to_string()),
            "sid": key.map(|k| k.sid),
            "station": key.and_then(|k| self.ensemble.services.get(&k.sid)).and_then(|s| s.label.as_ref()).map(|l| l.text.trim().to_string()),
            "dls": st.and_then(|s| s.dls.as_ref()).map(|d| d.text.clone()),
            "slide": st.is_some_and(|s| s.slide.is_some()),
            // (a new slide: the app fetches it again)
            "slideAt": st.and_then(|s| s.slide.as_ref()).and_then(|(h, _)| h["received"].as_i64()),
            "synced": self.signal.synced,
            "snr": self.signal.snr,
            "tunedForMs": self.tuned_at.elapsed().as_millis() as u64,
            // (since the last audio of the station: a gap the car's screen may show)
            "audioAgeMs": key.and_then(|k| self.last_audio.get(&k)).map(|t| t.elapsed().as_millis() as u64),
            "searching": self.mux_follow.searching(),
            // (the tuner works: without it the car says to plug it in, not that it searches)
            "device": self.device_running,
            // (a band scan by hand, not one in the background or one that goes on and on: the car shows its progress)
            "scan": self.scan.as_ref().filter(|s| !s.silent && s.plan.passes == 1).map(|s| json!({
                "channel": s.channels.get(s.index),
                "index": (s.index + 1).min(s.channels.len()),
                "total": s.channels.len(),
                "found": s.found,
            })),
        })
    }

    fn api_tune(&mut self, channel: Option<String>, sid: Option<u32>, who: &str, admin: bool) -> ApiReply {
        let channel = channel.map(|c| c.to_uppercase());
        if channel.is_none() && sid.is_none() {
            return error(400, "channel or sid needed");
        }
        if let Some(ch) = channel.as_deref() {
            if canonical_channel(ch).is_none() {
                return error(400, "no such channel");
            }
            if self.fixed_channel.as_deref().is_some_and(|f| !f.eq_ignore_ascii_case(ch)) {
                return error(409, "the receiver stays on its channel (--channel)");
            }
            if !admin && !crate::access::channel_allowed(&self.settings.access.allowed_channels, ch) {
                return error(403, "listeners may not tune to this channel (Settings > Access); an admin token may");
            }
        }
        let other = channel.as_deref().filter(|ch| Some(*ch) != self.channel.as_deref());
        if let Some(ch) = other {
            if self.scan.is_some() {
                self.stop_scan();
            }
            self.idle_since = None;
            log::info!("API ({who}): tunes to {ch}");
            if !self.tune(ch) {
                return error(409, "cannot tune to this channel (cable channels off, no stream on N1 to N19, or no receiver)");
            }
            self.main_service = None;
            for id in self.hub.ids_in(0) {
                self.hub.update(id, |c| c.service = None);
            }
        }
        if let Some(sid) = sid {
            let key = ServiceKey { sid, scids: 0 };
            // (tuned just now: the ensemble comes in a moment, the station is taken as it is)
            if other.is_none() && self.ensemble.eid.is_some() && !self.ensemble.services.contains_key(&sid) {
                return error(404, "no such service on the multiplex received now");
            }
            self.main_service = Some(key);
            self.settings.last_service = Some(sid);
            self.settings_dirty = true;
            if other.is_some() || self.dongle_active() {
                for id in self.hub.ids_in(0) {
                    self.hub.update(id, |c| c.service = Some(key));
                }
                self.hub.broadcast_main(text(&json!({"type": "select", "sid": sid, "scids": 0, "reason": "tuned"})));
            }
            log::info!("API ({who}): main station {}", self.service_name(sid));
        }
        self.update_decoding();
        self.broadcast_state();
        ok(json!({ "channel": self.channel, "mainService": self.main_service.map(|k| k.sid) }))
    }
}

/// A multiplex for monitoring: its ensemble and every station with its
/// DLS, loudness and errors (monitor.rs).
pub(super) fn mux_json(
    channel: &str,
    ens: &Ensemble,
    labels: &LongLabels,
    services: &HashMap<ServiceKey, ServiceState>,
    monitor: &crate::monitor::Monitor,
    history: bool,
) -> Value {
    let mut list: Vec<Value> = ens
        .services
        .values()
        .map(|s| {
            let v = view::service(ens, labels, s);
            let key = ServiceKey { sid: s.sid, scids: 0 };
            let (audio, errors) = monitor.station_json(channel, key, history);
            json!({
                "sid": v["sidHex"],
                "label": v["label"],
                "short": v["short"],
                "pty": v["ptyName"],
                "isAudio": v["isAudio"],
                "bitrate": v["bitrate"],
                "codec": v["codec"],
                "dls": services.get(&key).and_then(|st| st.dls.as_ref()).map(|d| d.text.clone()),
                // (the picture itself: /services/{sid}/slide?channel=)
                "slide": services
                    .get(&key)
                    .and_then(|st| st.slide.as_ref().or(st.vis_slide.as_ref()))
                    .map(|(meta, data)| json!({"received": meta["received"], "mime": meta["mime"], "size": data.len(), "seen": services.get(&key).and_then(|st| st.slide_seen)})),
                "audio": audio,
                "errors": errors,
            })
        })
        .collect();
    list.sort_by_key(|v| v["label"].as_str().unwrap_or("").to_lowercase());
    // the reception: the signal's minute, and the audio errors of all its stations together
    let mut quality = monitor.signal_json(channel, history);
    let (errors, aus) = list
        .iter()
        .fold((0u64, 0u64), |(e, n), s| (e + s["errors"]["auErrors"].as_u64().unwrap_or(0), n + s["errors"]["aus"].as_u64().unwrap_or(0)));
    if quality.is_object() {
        quality["auErrorPercent60"] = json!((aus > 0).then(|| (errors as f64 * 1000.0 / aus as f64).round() / 10.0));
    }
    json!({
        "channel": channel,
        "quality": quality,
        "ensemble": ens.eid.map(|eid| json!({
            "eid": format!("{eid:04X}"),
            "ecc": ens.ecc.map(|e| format!("{e:02X}")),
            "label": ens.label.as_ref().map(|l| l.text.clone()),
        })),
        "services": list,
    })
}

/// The kind of a channel's source: "edi", "eti" or "file".
fn source_kind(url: &str) -> &'static str {
    let u = url.trim().to_ascii_lowercase();
    if u.starts_with("edi") || u.starts_with("tcp") {
        "edi"
    } else if u.starts_with("eti") {
        "eti"
    } else if u.starts_with("file") {
        "file"
    } else {
        "other"
    }
}
