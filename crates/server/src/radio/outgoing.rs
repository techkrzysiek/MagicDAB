//! What the radio thread sends to clients: the hello and snapshot of a new client, the
//! state, signal, time and settings, the public status, and the JSON of these messages.

use super::*;

impl Radio {
    pub(super) fn ensemble_message(&mut self) -> hub::Out {
        if let Some(m) = &self.ensemble_msg {
            return m.clone();
        }
        let ch = self.channel.as_deref();
        let live = view::ensemble(&self.ensemble, &self.labels, ch, self.frequency);
        let mut v = match ch.and_then(|c| self.fig_cache.merged(c, &self.ensemble, &self.labels)) {
            Some((ens, labels, time)) => {
                let mut m = view::ensemble(&ens, &labels, ch, self.frequency);
                figcache::flag_cached(&mut m, &live, time);
                m
            }
            None => live,
        };
        v["type"] = json!("ensemble");
        // a service with a scrolling label keeps its place in the list
        if self.dyn_labels.any() {
            if let Some(list) = v["services"].as_array_mut() {
                // (two services may have the same name: then by SId, not by what they show)
                let key = |s: &Value| {
                    let sid = s["sid"].as_u64().unwrap_or(0) as u32;
                    (self.dyn_labels.usual(sid).unwrap_or_else(|| s["label"].as_str().unwrap_or("")).trim().to_lowercase(), sid)
                };
                list.sort_by_cached_key(key);
            }
        }
        let m = text(&v);
        self.ensemble_msg = Some(m.clone());
        m
    }

    /// Refresh the snapshot used by /api, /static_data and the link previews.
    pub(super) fn update_public(&self) {
        let ens = &self.ensemble;
        let key = self.main_service;
        let svc = key.and_then(|k| ens.services.get(&k.sid));
        let st = key.and_then(|k| self.services.get(&k));
        let country = ens.ecc.zip(ens.eid).and_then(|(e, id)| magicdab_dab::tables::country(e, (id >> 12) as u8));
        let primary = svc.and_then(|s| s.primary());
        let sc = primary.and_then(|c| c.subch_id).and_then(|id| ens.subchannels.get(&id));
        // FM frequencies of the service (FIG 0/21 for its PI)
        let af: Vec<f64> = svc
            .map(|s| {
                ens.frequency_info
                    .iter()
                    .filter(|f| (f.rm == 8 || f.rm == 9) && f.id == (s.sid & 0xFFFF))
                    .flat_map(|f| f.frequencies.iter().map(|e| e.khz as f64 / 1000.0))
                    .collect()
            })
            .unwrap_or_default();
        let tx = self.tii_codes.first().and_then(|c| {
            let t = self.txdb.find(
                ens.eid.unwrap_or(0),
                ens.ecc,
                c.main,
                c.sub,
                self.frequency,
                self.settings.location.as_ref().map(|l| (l.lat, l.lon)),
            )?;
            let (dist, azi) = match &self.settings.public_location() {
                Some(l) => {
                    let (d, a) = distance_azimuth(l.lat, l.lon, t.lat, t.lon);
                    (Some(d), Some(a))
                }
                None => (None, None),
            };
            Some(crate::public::TxInfo {
                name: t.label.clone(),
                city: t.location.clone(),
                country: t.country.clone(),
                dist_km: dist,
                azimuth: azi,
                erp_kw: t.power_kw,
                pol: t.polarization.clone(),
                id: format!("{}-{}", c.main, c.sub),
            })
        });
        let logo = svc.and_then(|s| {
            let ecc = s.ecc.or(ens.ecc).unwrap_or(0);
            self.spi.best_logo(s.sid, ecc, s.label.as_ref().map(|l| l.text.as_str()), ens.eid, self.service_list.sid_conflict(s.sid, ecc))
        });
        let info = crate::public::PublicInfo {
            no_index: self.settings.no_index,
            chat_enabled: self.settings.chat_enabled,
            station_name: self.settings.station_name.clone(),
            description: self.settings.description.clone(),
            lat: self.settings.public_location().map(|l| l.lat),
            lon: self.settings.public_location().map(|l| l.lon),
            channel: self.channel.clone(),
            frequency_khz: self.frequency,
            ensemble: ens.label.as_ref().map(|l| l.text.clone()).unwrap_or_default(),
            eid: ens.eid,
            ecc: ens.ecc,
            country_name: country.map(|c| c.1.to_string()).unwrap_or_default(),
            country_iso: country.map(|c| c.0.to_string()).unwrap_or_else(|| "UN".into()),
            sid: svc.map(|s| s.sid),
            label: svc.and_then(|s| s.label.as_ref()).map(|l| l.text.clone()).unwrap_or_default(),
            short: svc.and_then(|s| s.label.as_ref()).map(|l| l.short.clone()).unwrap_or_default(),
            pty: svc.and_then(|s| s.pty),
            dls: st.and_then(|s| s.dls.as_ref()).map(|d| d.text.clone()).unwrap_or_default(),
            stereo: st.and_then(|s| s.format.as_ref()).map(|(f, _)| f.stereo).unwrap_or(false),
            bitrate: sc.map(|x| x.bitrate),
            codec: primary.map(|c| if c.ctype == 63 { "DAB+" } else { "DAB" }).unwrap_or("").to_string(),
            synced: self.signal.synced,
            snr: self.signal.snr,
            listeners: self.hub.count(),
            af,
            tx,
            logo,
            map_id: crate::servermap::ServerMap::listed_id(&self.settings),
            private: !self.settings.public_server,
        };
        *self.public.write() = info;
    }

    pub(super) fn publish_label(&mut self, key: ServiceKey, label: DynamicLabel) {
        let m = text(&dls_json(key, &label));
        self.services.entry(key).or_default().dls = Some(label.clone());
        self.streams.set_title(key.sid, &label.text);
        self.hub.broadcast(m, |c| c.service == Some(key) && c.on_main());
        // short "now playing" line of every service for the service list
        let all = json!({"type": "dlsAll", "sid": key.sid, "scids": key.scids, "text": label.text});
        self.hub.broadcast(text(&all), |c| c.service != Some(key) && c.on_main());
    }

    pub(super) fn data_progress_json(&self) -> Value {
        data_progress_json(self.channel.as_deref(), &self.ensemble, &self.data_progress, true)
    }

    /// The progress of the data services of the main receiver to its pages,
    /// with the objects of the carousels to those that show them.
    pub(super) fn broadcast_data_progress(&self) {
        let (ch, ens, p) = (self.channel.as_deref(), &self.ensemble, &self.data_progress);
        self.hub.broadcast(text(&data_progress_json(ch, ens, p, false)), |c| c.on_main() && !c.subs.spi_carousel);
        self.hub.broadcast(text(&data_progress_json(ch, ens, p, true)), |c| c.on_main() && c.subs.spi_carousel);
    }

    pub(super) fn state_json(&self) -> Value {
        let dev = self.device.status();
        json!({
            "type": "state",
            "channel": self.channel,
            "frequency": view::khz(self.frequency),
            "device": dev,
            // why the tuner does not work, as a kind (the error itself, with
            // hosts or paths, is the admin's: the log)
            "deviceProblem": self.device_error.as_deref().filter(|_| !self.device_running).map(device_problem),
            // only the kind: hosts and file paths are for the admin (settings)
            "deviceConfig": {"type": serde_json::to_value(&self.settings.device).ok().and_then(|v| v["type"].as_str().map(String::from))},
            "gain": self.settings.gain,
            "scan": self.scan.as_ref().map(|s| json!({
                "running": true,
                "silent": s.silent,
                // (where a background scan goes back: a guest may pick a station
                // of that multiplex with the tuner locked, actions.ts)
                "returnTo": s.return_to.as_ref().map(|(c, _)| c.clone()),
                "index": s.index,
                "total": s.channels.len(),
                "channel": s.channels.get(s.index),
                "found": s.found,
                "stations": s.stations.len(),
                "dx": s.dx.as_ref().map(|d| json!({"mode": d.mode, "cycle": d.cycle + 1, "cycles": d.cycles})),
                // what keeps it on this channel, and for how long still (seconds)
                "wait": self.dxrec_remaining().map(|t| json!({"reason": "dxRecording", "seconds": t}))
                    .or_else(|| self.newmux_remaining().map(|t| json!({"reason": "newMux", "seconds": t}))),
                // (only the admin or the tuning password may stop it)
                "privileged": s.privileged,
            })),
            "listeners": self.hub.count(),
            "tunerLocked": self.settings.tuner_locked,
            "fixedChannel": self.fixed_channel,
            "input": if self.eti_input.is_some() { "eti" } else if self.dongle_active() { "dongle" } else { "rf" },
            "dongle": self.dtr100.as_ref().map(|d| d.status()),
            "etiConnected": self.eti_input.as_ref().map(|e| e.connected.load(std::sync::atomic::Ordering::Relaxed)),
            "mappedChannels": self.mapped_channels(),
            "recordedChannels": self.recorded_channels(),
            "noTuner": matches!(self.settings.device, DeviceConfig::None),
            "mainService": self.main_service.map(|k| k.sid),
            // the listener's receiver (0: the main one) and the main one's channel (radio/slots.rs)
            "slot": 0,
            "mainChannel": self.channel,
            // the computer cannot keep up with the receiver: % of the input lost, the receiver thread's CPU
            "overload": self.overload.active().then(|| json!({"lost": r1(self.overload.lost), "cpu": self.overload.cpu.map(|c| c.round())})),
        })
    }

    pub(super) fn broadcast_state(&self) {
        self.hub.broadcast_main(text(&self.state_json()));
        // (the listeners of the side slots see where the main receiver is)
        self.broadcast_side_state();
    }

    pub(super) fn signal_json(&self) -> Value {
        let mut v = signal_json(&self.signal, &self.device.status());
        // two multiplexes on the channel: their EIds as far as known. Both from
        // FIG 0/0 where both come through; else the one decoded and those heard
        // on the channel here in the last 90 days, by the service list and the
        // change log (one decoded and in the list, the other in the change log
        // from a time it came through alone)
        if self.signal_mixed() {
            let mut ids = self.signal.cochannel.clone();
            ids.extend(self.ensemble.eid);
            if let Some(ch) = &self.channel {
                ids.extend(self.eids_on_channel(ch));
            }
            ids.sort();
            ids.dedup();
            v["cochannel"] = json!(ids.iter().map(|e| format!("{e:04X}")).collect::<Vec<_>>());
        }
        if self.eti_input.is_some() {
            v["input"] = json!("eti");
        } else if let Some(d) = self.dtr100.as_ref().filter(|_| self.dongle_active()) {
            let st = d.status();
            v["input"] = json!("dongle");
            v["bars"] = json!(st.locked.map(|_| st.bars).unwrap_or(0));
            v["cer"] = json!(st.cer);
            // (the dongle's own level: no samples here to measure one from)
            v["rfLevel"] = json!(st.locked.and(st.rf_level));
            v["rssi"] = json!(st.locked.and(st.rssi));
            // (the chip's own SNR: the receiver sees no null symbol to measure one)
            if let Some(snr) = st.locked.and(st.snr) {
                v["snr"] = json!(snr);
                v["chipSnr"] = json!(snr);
            }
        }
        v
    }

    pub(super) fn time_json(&self) -> Value {
        time_json(self.time, &self.ensemble)
    }

    pub(super) fn hello_json(&self, client: u64) -> Value {
        json!({
            "type": "hello",
            "version": VERSION,
            "sourceUrl": if self.settings.source_url.is_empty() { SOURCE_URL } else { self.settings.source_url.as_str() },
            "clientId": client,
            "stationName": self.settings.station_name,
            "description": self.settings.description,
            "admin": self.hub.is_admin(client),
            // inside another program (embed.rs): its own tunnel and map settings hidden
            "embedded": crate::embed::embedded(),
            // the program can play the sound itself (a page on this computer)
            "speaker": self.speaker_possible(client),
            // the main receiver's stations also through /audio/<SId> (not on a private server)
            "audioSocket": self.settings.public_server,
            "chat": self.settings.chat_enabled,
            "tunerLocked": self.settings.tuner_locked,
            "fixedChannel": self.fixed_channel,
            "mappedChannels": self.mapped_channels(),
            "recordedChannels": self.recorded_channels(),
            "noTuner": matches!(self.settings.device, DeviceConfig::None),
            // (the dead zone: others see none, or a made-up one; radio/gps.rs)
            "location": if self.hub.is_admin(client) { self.settings.location.clone() } else { self.settings.public_location() },
            "channels": self.settings.channels().iter().map(|(n, f)| json!({"name": n, "frequency": f})).collect::<Vec<_>>(),
            "txdb": { "count": self.txdb.count, "updated": self.txdb.updated, "remote": self.txdb.remote_count(), "magicdab": self.settings.txdb.magicdab, "sources": self.txremote.sources() },
            "opusBitrate": self.settings.opus_bitrate,
            // a tuning password exists, this client gave it; the channels of the listeners (empty: all)
            "tunePassword": self.settings.access.tune_password_hash.is_some(),
            "tuner": self.hub.update(client, |c| c.tuner).unwrap_or(false),
            "allowedChannels": self.settings.access.allowed_channels,
            // listeners tune the mapped channels on receivers of their own
            "listenerMultiplex": self.own_multiplex_on(),
            "backgroundImage": self.settings.background_image,
            // (everyone: visitors are asked to log in, the admin is walked through it)
            "setupPending": self.settings.setup_pending,
            // a private server: this client was let in (radio/gate.rs)
            "private": !self.settings.public_server,
        })
    }

    pub(super) fn service_list_json(&self) -> Value {
        let mut v = json!({"type": "serviceList", "ensembles": self.service_list.ensembles});
        for e in v["ensembles"].as_array_mut().into_iter().flatten() {
            e["frequency"] = json!(e["frequency"].as_u64().and_then(|f| view::khz(f as u32)));
        }
        v
    }

    /// The transmitters this receiver heard (the TII codes of the station list,
    /// kept 30 days, each with when it was last heard), with their sites from
    /// the transmitter list and the distance from the receiver: the admin's
    /// own location, the public one (or none) for the others.
    pub(super) fn heard_tx_json(&self, client: u64) -> Value {
        let loc = if self.hub.is_admin(client) { self.settings.location.clone() } else { self.settings.public_location() };
        let near = loc.as_ref().map(|l| (l.lat, l.lon));
        // (by multiplex and code: a code of the other multiplex on a channel
        // may be kept with both, heard with each; the latest)
        let mut rows: Vec<((u16, String), i64, Value)> = Vec::new();
        for e in &self.service_list.ensembles {
            let others = self.eids_on_channel(&e.channel);
            for code in &e.tii {
                let Some((main, sub)) = code.split_once('-').and_then(|(m, s)| Some((m.parse::<u8>().ok()?, s.parse::<u8>().ok()?))) else {
                    continue;
                };
                let tx = self.txdb.find_on_channel(e.eid, &others, (e.ecc != 0).then_some(e.ecc), main, sub, e.frequency, near);
                let (distance, azimuth) = match (&loc, tx) {
                    (Some(l), Some(t)) => {
                        let (d, a) = crate::txdb::distance_azimuth(l.lat, l.lon, t.lat, t.lon);
                        (Some((d * 10.0).round() / 10.0), Some((a * 10.0).round() / 10.0))
                    }
                    _ => (None, None),
                };
                // (the other multiplex's transmitter: the row is that multiplex's)
                let (eid, label) = match tx.filter(|t| t.eid != e.eid) {
                    Some(t) => {
                        let own = self.service_list.ensembles.iter().find(|x| x.eid == t.eid && x.channel == e.channel);
                        (t.eid, own.map_or_else(|| t.label.clone(), |x| x.label.clone()))
                    }
                    None => (e.eid, e.label.clone()),
                };
                let heard = e.tii_heard.get(code).copied().unwrap_or(e.last_seen);
                let key = (eid, code.clone());
                if rows.iter().any(|(k, h, _)| *k == key && *h >= heard) {
                    continue;
                }
                rows.retain(|(k, _, _)| *k != key);
                rows.push((
                    key,
                    heard,
                    json!({
                        "channel": e.channel,
                        "frequency": e.frequency,
                        "eid": format!("{eid:04X}"),
                        "label": label,
                        "code": code,
                        "heard": heard,
                        "tx": tx,
                        "distance": distance,
                        "azimuth": azimuth,
                    }),
                ));
            }
        }
        let rows: Vec<Value> = rows.into_iter().map(|(_, _, v)| v).collect();
        json!({"type": "heardTx", "rows": rows, "now": crate::servicelist::now()})
    }

    /// The multiplexes heard on `channel` here in the last 90 days, by the
    /// service list and the change log (one decoded and in the list, the other
    /// in the change log from a time it came through alone).
    pub(super) fn eids_on_channel(&self, channel: &str) -> Vec<u16> {
        eids_on_channel(&self.service_list, &self.changes, channel)
    }

    /// The SoapySDR receivers found, the one in use first when the search
    /// does not find it again (an Airspy's driver lists only receivers it
    /// can open, so not the one open).
    fn soapy_devices(&self) -> Vec<Value> {
        let mut list = magicdab_sdr::list_soapy();
        if let DeviceConfig::Soapy { args, .. } = &self.settings.device {
            let (args, st) = (args.trim(), self.device.status());
            if st.kind == "soapy" && st.connected && !args.is_empty() && !list.iter().any(|(a, _)| a == args) {
                list.insert(0, (args.to_string(), st.name));
            }
        }
        list.into_iter().map(|(args, label)| json!({"args": args, "label": label})).collect()
    }

    /// The settings for an admin's page: what is secret in them stays here.
    fn without_secrets(settings: &config::Settings) -> Value {
        let mut s = serde_json::to_value(settings).unwrap_or(json!({}));
        if let Some(o) = s.as_object_mut() {
            o.remove("adminPasswordHash");
            if let Some(a) = o.get_mut("access").and_then(|a| a.as_object_mut()) {
                let set = a.remove("tunePasswordHash").is_some_and(|h| !h.is_null());
                a.insert("tunePasswordSet".into(), json!(set));
            }
            // (the token of the map entry stays in the server)
            if let Some(m) = o.get_mut("serverMap").and_then(|m| m.as_object_mut()) {
                m.remove("entry");
            }
            // the tunnel's token, the Discord webhooks (who has the address of
            // one posts to its channel) and the tokens of the Telegram bots too:
            // the interface learns only that there is one, and its place in the
            // list to keep it
            if let Some(t) = o.get_mut("tunnel").and_then(|t| t.as_object_mut()) {
                let set = t.insert("token".into(), json!("")).is_some_and(|v| v.as_str().is_some_and(|s| !s.is_empty()));
                t.insert("hasToken".into(), json!(set));
            }
            for (list, secret) in [("discordWebhooks", "url"), ("telegramChats", "token")] {
                for (i, h) in o.get_mut(list).and_then(|h| h.as_array_mut()).into_iter().flatten().enumerate() {
                    if let Some(h) = h.as_object_mut() {
                        h.insert(secret.into(), json!(""));
                        h.insert("id".into(), json!(i));
                    }
                }
            }
        }
        s
    }

    pub(super) fn settings_json(&self) -> Value {
        json!({
            "type": "settings",
            "settings": Self::without_secrets(&self.settings),
            "rtlsdrDevices": magicdab_sdr::list_rtlsdr(),
            // (SoapySDR receivers: their arguments and names; none without libSoapySDR)
            "soapyDevices": self.soapy_devices(),
            // (false: the interface shows no FM settings, Android)
            "fmAvailable": crate::fmradio::AVAILABLE,
            // the GPS (gps.rs): its state and the last fix
            "gpsStatus": self.gps.status.lock().json(),
            // (the Android app: the phone's GPS; a serial GPS and gpsd elsewhere)
            "gpsPhone": cfg!(target_os = "android"),
            "fmPorts": magicdab_fm::tuner::list_ports(),
            "fmAudioDevices": magicdab_fm::capture::list_devices(),
            "clients": self.hub.list(),
            "tunnel": self.tunnel.status(),
            "torExits": crate::access::get().tor_status(),
            "refusedNetworks": crate::access::get().networks_status(),
            "serverMap": self.server_map.status(),
            // set again at every start: changing them here lasts until then
            "passwordFromEnv": std::env::var("MAGICDAB_ADMIN_PASSWORD").is_ok_and(|p| !p.is_empty()),
            "deviceFromArgs": self.device_from_args,
            // Windows: whether the firewall lets other devices in (null elsewhere)
            "firewall": crate::firewall::status(),
        })
    }

    pub(super) fn send_snapshot(&mut self, client: u64) {
        let hello = self.hello_json(client);
        self.hub.send(client, text(&hello));
        self.hub.send(client, text(&self.state_json()));
        self.hub.send(client, text(&self.service_list_json()));
        let ens = self.ensemble_message();
        self.hub.send(client, ens);
        self.hub.send(client, text(&self.signal_json()));
        self.hub.send(client, text(&self.time_json()));
        self.hub.send(client, text(self.tii_for(client)));
        if self.settings.mux_follow {
            self.hub.send(client, text(&self.follow_json()));
        }
        self.hub.send(client, text(&self.spi.list_json(&self.logo_sids())));
        self.hub.send(client, text(&self.spi.epg_index_json()));
        if !self.dx_results.is_empty() {
            self.hub.send(client, text(&self.dx_json()));
        }
        self.hub.send(client, text(&self.dx_hidden.json()));
        self.hub.send(client, text(&dls_lines_json(&self.services)));
        let recent: Vec<&changes::ChangeEvent> = self.changes.recent.iter().rev().take(200).collect();
        self.hub.send(client, text(&json!({"type": "changeLog", "events": recent})));
        self.hub.send(client, text(&self.ann_log.json()));
        if let Some(fm) = &self.fm {
            self.hub.send(client, text(&fm.state_json()));
            self.hub.send(client, text(&fm.scan_json()));
        }
        if !self.link_source.is_null() {
            self.hub.send(client, text(&self.link_source));
        }
        self.initial_pending.insert(client, Instant::now());
        if self.hub.is_admin(client) {
            self.hub.send(client, text(&self.settings_json()));
            self.send_dxrec_list(client);
        }
    }

    pub(super) fn send_service_data(&self, client: u64, key: ServiceKey) {
        let cached = self.slide_key(key.sid).and_then(|k| self.slide_cache.get(&k));
        send_service_state(&self.hub, client, key, self.services.get(&key), cached);
    }

    pub(super) fn notice(&self, client: u64, level: &str, message: &str) {
        self.hub.send(client, text(&json!({"type": "notice", "level": level, "message": message})));
    }
}

/// What a client gets of a service it selects: the last slide of the
/// multiplex (`cached`, unless one is being shown), format, DLS, slide.
pub(super) fn send_service_state(
    hub: &Hub,
    client: u64,
    key: ServiceKey,
    st: Option<&ServiceState>,
    cached: Option<&(Value, Arc<Vec<u8>>)>,
) {
    if !st.is_some_and(|st| st.slide.is_some()) {
        if let Some((h, data)) = cached {
            hub.send(client, binary(BIN_IMAGE, &super::slides::cached_slide_header(h), data));
        }
    }
    let Some(st) = st else { return };
    if let Some((f, br)) = &st.format {
        hub.send(client, text(&format_json(key, f, *br)));
    }
    if let Some(d) = &st.dls {
        hub.send(client, text(&dls_json(key, d)));
    }
    if let Some((h, data)) = &st.slide {
        hub.send(client, binary(BIN_IMAGE, h, data));
    }
    if let Some(p) = &st.slide_progress {
        hub.send(client, text(&slide_progress_json(key, Some(p))));
    }
    if let Some((h, data)) = &st.vis_slide {
        hub.send(client, binary(BIN_IMAGE, h, data));
    }
    if let Some(t) = &st.vis_text {
        hub.send(client, text_json_vis(key, t));
    }
    if let Some(s) = &st.stats {
        hub.send(client, text(&stats_json(key, s)));
    }
}

/// The "now playing" line of every service (the service list): by SId, a
/// secondary component's by "SId:SCIdS".
pub(super) fn dls_lines_json(services: &HashMap<ServiceKey, ServiceState>) -> Value {
    let name = |k: &ServiceKey| if k.scids == 0 { k.sid.to_string() } else { format!("{}:{}", k.sid, k.scids) };
    let lines: serde_json::Map<String, Value> =
        services.iter().filter_map(|(k, st)| st.dls.as_ref().map(|d| (name(k), json!(d.text)))).collect();
    json!({"type": "dlsAllBulk", "lines": lines})
}

/// "Label (SId)" of a service of an ensemble.
pub(super) fn service_label(ens: &Ensemble, sid: u32) -> String {
    let label = ens.services.get(&sid).and_then(|s| s.label.as_ref()).map(|l| l.text.trim().to_string());
    match label {
        Some(l) if !l.is_empty() => format!("{l} ({sid:04X})"),
        _ => format!("{sid:04X}"),
    }
}

pub(super) fn format_json(key: ServiceKey, f: &AudioFormat, bitrate: u16) -> Value {
    json!({
        "type": "audioFormat",
        "sid": key.sid,
        "scids": key.scids,
        "codec": f.codec,
        "sampleRate": f.sample_rate,
        "channels": f.channels,
        "sbr": f.sbr,
        "ps": f.ps,
        "stereo": f.stereo,
        "bitrate": bitrate,
    })
}

pub(super) fn signal_json(s: &SignalInfo, dev: &magicdab_sdr::DeviceStatus) -> Value {
    json!({
        "type": "signal",
        "synced": s.synced,
        "signal": s.signal,
        "snr": r1(s.snr),
        // (the SNR shown is the null symbol's; with a second multiplex on the
        // channel the lower of it and what the points show)
        "snrNull": r1(s.snr_null),
        "mer": r1(s.mer),
        // (raw, the last frame's, TII included: for gain control)
        "nullSnr": r1(s.null_snr),
        "freqOffset": r1(s.freq_offset),
        "fibErrorRate": s.fib_error_rate,
        "ficBer": s.fic_ber,
        "fibTotal": s.fib_total,
        "fibErrors": s.fib_errors,
        "gain": dev.gain_db.map(r1),
        "gainIndex": dev.gain_index,
        "rfLevel": dev.rf_level.map(r1),
        "position": dev.position,
        "duration": dev.duration,
        // (a second multiplex on the channel: what neither can be decoded through)
        "interference": s.interference,
        "cochannel": s.cochannel.iter().map(|e| format!("{e:04X}")).collect::<Vec<_>>(),
    })
}

pub(super) fn time_json(time: Option<DabTime>, ens: &Ensemble) -> Value {
    match time {
        Some(t) => json!({"type": "time", "utc": t.unix(), "lto": ens.lto.unwrap_or(0)}),
        None => json!({"type": "time", "utc": null}),
    }
}

/// `objects`: with the objects of each carousel (the SPI view shows them).
pub(super) fn data_progress_json(channel: Option<&str>, ens: &Ensemble, progress: &DataProgress, objects: bool) -> Value {
    let items: Vec<Value> = progress
        .iter()
        .map(|((sid, scid), (ua, p, _, list))| {
            let label = ens.services.get(sid).and_then(|s| s.label.as_ref()).map(|l| l.text.clone());
            let mut v = json!({"sid": format!("{sid:X}"), "scid": scid, "ua": ua, "label": label, "objects": p.objects, "objectsDone": p.objects_done, "bytes": p.bytes, "bytesDone": p.bytes_done, "segments": p.segments, "segmentsTotal": p.segments_total, "pass": crate::carousel::info(channel, *sid, *scid)});
            if objects {
                v["list"] = json!(list);
            }
            v
        })
        .collect();
    json!({"type": "dataProgress", "channel": channel, "items": items})
}

/// Note the progress of a carousel (the log tells when one starts and completes).
pub(super) fn note_data_progress(
    map: &mut DataProgress,
    ch: &str,
    sid: u32,
    scid: u16,
    ua_type: u16,
    progress: magicdab_dab::mot::CarouselProgress,
    objects: Vec<magicdab_dab::mot::CarouselObject>,
) {
    let e = match map.entry((sid, scid)) {
        std::collections::hash_map::Entry::Vacant(v) => {
            if progress.objects > 0 {
                log::info!(
                    "SPI {ch}: service {sid:X} (UA {ua_type:#05x}) carousel with {} objects, {} kB",
                    progress.objects,
                    progress.bytes / 1024
                );
            } else {
                log::info!("SPI {ch}: receiving service {sid:X} (UA {ua_type:#05x}), objects with their own headers");
            }
            v.insert((ua_type, progress, false, Vec::new()))
        }
        std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
    };
    e.1 = progress;
    e.3 = objects;
    if progress.objects > 0 && progress.objects_done == progress.objects && !e.2 {
        e.2 = true;
        log::info!("SPI {ch}: carousel of service {sid:X} complete ({} objects)", progress.objects);
    }
}

pub(super) fn dls_json(key: ServiceKey, d: &DynamicLabel) -> Value {
    json!({"type": "dls", "sid": key.sid, "scids": key.scids, "text": d.text, "tags": d.tags, "itemToggle": d.item_toggle, "itemRunning": d.item_running})
}

pub(super) fn text_json_vis(key: ServiceKey, t: &str) -> hub::Out {
    text(&json!({"type": "visText", "sid": key.sid, "scids": key.scids, "text": t}))
}

/// "1h 5m", "3m 12s" or "40s".
pub(super) fn duration(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}h {}m", secs / 3600, secs % 3600 / 60)
    } else if secs >= 60 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// Slide being received (`progress` null when none is).
pub(super) fn slide_progress_json(key: ServiceKey, p: Option<&magicdab_dab::mot::ObjectProgress>) -> Value {
    json!({"type": "slideProgress", "sid": key.sid, "scids": key.scids, "progress": p})
}

pub(super) fn stats_json(key: ServiceKey, s: &AudioStats) -> Value {
    let mut v = serde_json::to_value(s).unwrap_or(json!({}));
    v["type"] = json!("stats");
    v["sid"] = json!(key.sid);
    v["scids"] = json!(key.scids);
    v
}

/// The kind of an input device's error, for the interface: another program
/// has it, it is not plugged in, no driver, the library or its DLL missing.
fn device_problem(e: &str) -> &'static str {
    let code = |c: &str| e.contains(&format!("(error {c})"));
    if code("-3") {
        "access"
    } else if code("-6") {
        "busy"
    } else if code("-1") || code("-4") || code("-5") {
        "missing"
    } else if code("-12") {
        "driver"
    } else if e.contains("is not next to the program") {
        "unzip"
    } else if e.contains("librtlsdr not found") {
        "library"
    } else if e.starts_with("SoapySDR held") {
        // (what to do first: start the SDRplay API service, then try again)
        if e.contains("SDRplay API service disabled") {
            "held_sdrplay_disabled"
        } else if e.contains("SDRplay API service stopped") {
            "held_sdrplay_stopped"
        } else {
            "held"
        }
    } else if e.starts_with("SDRplay API service disabled") {
        "sdrplay_disabled"
    } else if e.starts_with("SDRplay API service stopped") {
        "sdrplay_stopped"
    } else {
        "other"
    }
}

/// `Radio::eids_on_channel` (for a caller holding a part of the radio).
pub(super) fn eids_on_channel(list: &crate::servicelist::ServiceList, changes: &crate::changes::ChangeTracker, channel: &str) -> Vec<u16> {
    let since = crate::servicelist::now() - 90 * 86400;
    let mut ids: Vec<u16> = list.ensembles.iter().filter(|e| e.channel == channel && e.last_seen >= since).map(|e| e.eid).collect();
    ids.extend(changes.eids_on(channel, since));
    ids.sort();
    ids.dedup();
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_sdrplay_api_service_is_told_apart_from_a_crash() {
        assert_eq!(
            device_problem("SDRplay API service disabled: start it (Windows Services, SDRplay API Service, startup type Automatic)"),
            "sdrplay_disabled"
        );
        assert_eq!(
            device_problem("SDRplay API service stopped: start it (Windows Services, SDRplay API Service, startup type Automatic)"),
            "sdrplay_stopped"
        );
        let held = "SoapySDR held: MagicDAB ended while closing \"driver=sdrplay\", the driver crashed?";
        assert_eq!(device_problem(&format!("{held} (SDRplay API service disabled)")), "held_sdrplay_disabled");
        assert_eq!(device_problem(&format!("{held} (SDRplay API service stopped)")), "held_sdrplay_stopped");
        assert_eq!(device_problem(&format!("{held} (SDRplay: is the SDRplay API service running?)")), "held");
    }

    #[test]
    fn the_page_gets_no_webhook_and_no_token() {
        let token = crate::telegram::fake::TOKEN;
        let s = config::Settings {
            admin_password_hash: Some("a-hash".into()),
            discord_webhooks: vec![config::Webhook { url: "https://discord.com/api/webhooks/1/a".into(), lang: Some("pl".into()) }],
            telegram_chats: [("-1001234567890", Some("nl")), ("@example", None)]
                .map(|(chat, lang)| config::TelegramChat { token: token.into(), chat: chat.into(), lang: lang.map(String::from) })
                .into(),
            ..Default::default()
        };
        let page = Radio::without_secrets(&s);
        let sent = page.to_string();
        assert!(!sent.contains("example-token") && !sent.contains("webhooks/1") && !sent.contains("a-hash"), "{sent}");
        assert_eq!(page["discordWebhooks"], json!([{"id": 0, "url": "", "lang": "pl"}]));
        assert_eq!(
            page["telegramChats"],
            json!([{"id": 0, "token": "", "chat": "-1001234567890", "lang": "nl"}, {"id": 1, "token": "", "chat": "@example", "lang": null}])
        );
        // sent back as it is, the list keeps its tokens
        let back = crate::telegram::chats_from(page["telegramChats"].as_array().unwrap(), &s.telegram_chats);
        assert_eq!(back, (s.telegram_chats, false));
    }
}
