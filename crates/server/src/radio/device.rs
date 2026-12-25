//! The input of the main receiver: the device (RTL-SDR, rtl_tcp, the DTR-100, or a stream or
//! recording mapped to the channel), tuning, the gain, overload, and which services are decoded.

use super::*;

/// The device of `config` with the frequency correction of the settings: the
/// interface sets that one (the device's own `ppm` stays 0), so it has to be
/// given to every device opened, not only when it changes; else a restart
/// tuned with 0 while the settings showed the value.
pub(super) fn open_device(config: &DeviceConfig, ppm: i32) -> Box<dyn InputDevice> {
    let mut device = magicdab_sdr::open(config);
    if ppm != 0 {
        device.set_ppm(ppm);
    }
    device
}

/// An rtl_tcp server far away whose header named no tuner (none at all, e.g.
/// a modulator that streams one multiplex): it stays on one channel. Not
/// known before it answered; rtl_tcp on this machine is a stick of its own.
fn tcp_single_mux(device: &DeviceConfig, tcp_tuner: Option<bool>) -> bool {
    matches!(device, DeviceConfig::RtlTcp { .. }) && !device.local_rtltcp() && tcp_tuner == Some(false)
}

impl Radio {
    pub(super) fn start_device(&mut self, freq_khz: u32) {
        let queue = self.rx.queue.clone();
        let rec = self.raw_recorder.clone();
        let done = self.raw_done.clone();
        let samples_at = self.samples_at.clone();
        let off = self.samples_off.clone();
        samples_at.store(now_ms(), Ordering::Relaxed);
        let cb: magicdab_sdr::SampleCallback = Arc::new(move |s| {
            samples_at.store(now_ms(), Ordering::Relaxed);
            if off.load(Ordering::Relaxed) {
                return;
            }
            queue.push(s);
            // (one lock at a time: the radio thread takes them the other way round)
            let finished = {
                let mut r = rec.lock();
                let complete = r.as_mut().is_some_and(|recorder| !recorder.push(s));
                if complete {
                    r.take()
                } else {
                    None
                }
            };
            if let Some(rr) = finished {
                let p = rr.finish();
                *done.lock() = Some(p);
            }
        });
        self.device.set_gain_mode(self.settings.gain.clone());
        match self.device.start(freq_khz * 1000, cb) {
            Ok(()) => {
                self.device_running = true;
                if self.device_error.take().is_some() {
                    self.broadcast_state();
                }
                self.device.set_gain_mode(self.settings.gain.clone());
                log::info!("input device started: {}", self.device.status().name);
            }
            Err(e) => {
                self.device_running = false;
                let e = e.to_string();
                let new = self.device_error.as_ref() != Some(&e);
                if new {
                    log::error!("cannot start input device: {e} (trying again)");
                }
                self.device_error = Some(e);
                // (the interface shows why: radio/outgoing.rs, the state's device)
                if new {
                    self.broadcast_state();
                }
            }
        }
    }

    pub(super) fn reopen_device(&mut self) {
        self.device.stop();
        self.device = open_device(&self.settings.device, self.settings.ppm);
        self.input = self.settings.device.clone();
        self.device_running = false;
        self.device_error = None;
        if self.scan.is_some() {
            self.stop_scan();
        }
        self.tcp_tuner = None;
        self.fixed_channel = self.compute_fixed_channel();
        if !matches!(self.settings.device, DeviceConfig::Dtr100) {
            self.dtr100 = None;
        }
        if let Some(ch) = self.fixed_channel.clone() {
            self.channel = None;
            self.tune(&ch);
            self.broadcast_state();
            return;
        }
        if matches!(self.settings.device, DeviceConfig::Dtr100) {
            if let Some(ch) = self.channel.take() {
                self.tune(&ch);
            }
            self.broadcast_state();
            return;
        }
        let f = self.frequency;
        if f > 0 {
            self.start_device(f);
            self.apply_gain_ceiling();
            self.rx.queue.reset();
            self.awaiting_retune = true;
        }
        self.broadcast_state();
    }

    /// Remember the rarely transmitted FIC information of the current ensemble.
    pub(super) fn observe_fig_cache(&mut self) {
        self.last_fig_observe = Instant::now();
        let Some(ch) = self.channel.clone() else { return };
        if self.ensemble.eid.is_none() {
            return;
        }
        let complete = self.tuned_at.elapsed() > figcache::COMPLETE_AFTER;
        self.fig_cache.observe(&ch, &self.ensemble, &self.labels, complete);
    }

    /// ETI / EDI stream mapped to a channel.
    pub(super) fn mapped_source(&self, channel: &str) -> Option<etiinput::Source> {
        self.settings.channel_maps.iter().find(|m| m.channel.eq_ignore_ascii_case(channel)).and_then(|m| etiinput::Source::parse(&m.url))
    }

    pub(super) fn mapped_channels(&self) -> Vec<String> {
        self.settings
            .channel_maps
            .iter()
            .filter(|m| etiinput::Source::parse(&m.url).is_some() || m.file().is_some())
            .map(|m| m.channel.clone())
            .collect()
    }

    /// Recording played as the tuner of `channel`.
    pub(super) fn mapped_file(&self, channel: &str) -> Option<String> {
        self.settings.channel_maps.iter().find(|m| m.channel.eq_ignore_ascii_case(channel)).and_then(|m| m.file()).map(|p| p.to_string())
    }

    pub(super) fn recorded_channels(&self) -> Vec<String> {
        self.settings.channel_maps.iter().filter(|m| m.file().is_some()).map(|m| m.channel.clone()).collect()
    }

    /// The fixed channel and station of the settings, now: the receiver goes
    /// there, its listeners with it.
    pub(super) fn apply_locks(&mut self) {
        self.channel_arg = self.settings.lock_channel.clone().filter(|c| canonical_channel(c).is_some());
        self.service_lock = self.settings.lock_service.as_deref().and_then(|s| u32::from_str_radix(s, 16).ok()).filter(|s| *s != 0);
        log::info!(
            "fixed channel {}, fixed station {}",
            self.channel_arg.as_deref().unwrap_or("none"),
            self.service_lock.map(|s| format!("{s:X}")).unwrap_or_else(|| "none".into())
        );
        self.refresh_fixed_channel();
        if let Some(k) = self.service_lock.map(|sid| ServiceKey { sid, scids: 0 }) {
            if self.main_service != Some(k) {
                self.main_service = Some(k);
                for id in self.hub.ids_in(0) {
                    self.hub.update(id, |c| c.service = Some(k));
                }
                self.hub.broadcast_main(text(&json!({"type": "select", "sid": k.sid, "scids": k.scids, "reason": "fixed"})));
                self.update_decoding();
            }
        }
        // (listeners' own multiplexes need a receiver that may tune)
        self.check_slots();
        self.broadcast_state();
    }

    /// The fixed channel now (settings, input): the receiver goes there.
    pub(super) fn refresh_fixed_channel(&mut self) {
        let fixed = self.compute_fixed_channel();
        if fixed == self.fixed_channel {
            return;
        }
        self.fixed_channel = fixed;
        if let Some(ch) = self.fixed_channel.clone() {
            if self.scan.is_some() {
                self.stop_scan();
            }
            if self.channel.as_deref() != Some(ch.as_str()) {
                self.channel = None;
                self.tune(&ch);
            }
        }
    }

    /// Only the entries of `channel` in the service list: the others (e.g.
    /// the same stream found on every channel by earlier scans) mean nothing
    /// for an input with a single channel.
    pub(super) fn keep_only_channel(&mut self, channel: &str) {
        let n = self.service_list.ensembles.len();
        self.service_list.ensembles.retain(|e| e.channel == channel);
        if self.service_list.ensembles.len() != n {
            self.service_list.save(&self.data_dir);
            self.hub.broadcast_all(text(&self.service_list_json()));
        }
    }

    /// The rtl_tcp server's header, once it answered: a tuner tunes like a
    /// stick, a server without one stays on one channel.
    pub(super) fn tcp_tuner_tick(&mut self) {
        // (not while a recording or a stream mapped to the channel replaces it)
        if !matches!(self.input, DeviceConfig::RtlTcp { .. }) || !self.device_running {
            return;
        }
        let status = self.device.status();
        if !status.connected {
            return;
        }
        // (no header, or a tuner librtlsdr does not know: tuner None)
        let tuner = status.tuner.is_some() && !status.headerless;
        if self.tcp_tuner == Some(tuner) {
            return;
        }
        self.tcp_tuner = Some(tuner);
        match &status.tuner {
            Some(t) if tuner => log::info!("rtl_tcp server with a tuner ({t}): it tunes"),
            _ => log::info!("rtl_tcp server without a tuner (e.g. a modulator): it stays on one channel"),
        }
        let was = self.fixed_channel.clone();
        self.refresh_fixed_channel();
        if was.is_none() {
            if let Some(ch) = self.fixed_channel.clone().filter(|_| tcp_single_mux(&self.settings.device, self.tcp_tuner)) {
                self.keep_only_channel(&ch);
            }
        }
        self.check_slots();
        self.broadcast_state();
    }

    /// An rtl_tcp server with a tuner tunes like a stick (rtl_tcp on this
    /// machine always does); one without (no header, e.g. a modulator)
    /// streams one multiplex and recordings contain a single channel: such
    /// inputs stay on one channel.
    pub(super) fn compute_fixed_channel(&self) -> Option<String> {
        match self.settings.device {
            DeviceConfig::RawFile { .. } => self
                .device
                .status()
                .frequency
                .checked_div(1000)
                .and_then(magicdab_dab::consts::channel_name)
                .map(|c| c.to_string())
                .or_else(|| self.channel_arg.clone())
                .or_else(|| Some("5A".into())),
            DeviceConfig::RtlTcp { .. } if tcp_single_mux(&self.settings.device, self.tcp_tuner) => {
                self.channel_arg.clone().or_else(|| Some("5A".into()))
            }
            _ => self.channel_arg.clone(),
        }
    }

    /// Whether the SNR based gain optimiser drives the software AGC ceiling.
    pub(super) fn gain_seek_active(&self) -> bool {
        matches!(self.settings.gain, GainMode::Software)
            && matches!(
                self.settings.device,
                DeviceConfig::RtlSdr { .. } | DeviceConfig::RtlTcp { .. } | DeviceConfig::Soapy { .. } | DeviceConfig::HackRf { .. }
            )
    }

    /// Apply the learned (or default) gain ceiling of the current channel.
    pub(super) fn apply_gain_ceiling(&mut self) {
        if !self.gain_seek_active() || !self.device_running {
            return;
        }
        let Some(ch) = self.channel.clone() else { return };
        let gains = self.device.status().gains;
        if let Some(c) = self.gain_seek.retune(&ch, &gains) {
            self.device.set_gain_ceiling(Some(c), true);
        }
    }

    pub(super) fn tune(&mut self, channel: &str) -> bool {
        // (the cable channels only when the settings allow them, a virtual one only
        // with a stream: it is never for the tuner)
        if !self.settings.has_channel(channel) {
            return false;
        }
        self.last_audio.clear();
        self.sync_lost_at = None;
        self.first_sync = None;
        self.first_audio_logged = false;
        let Some(channel) = canonical_channel(channel).map(str::to_string) else { return false };
        if self.fixed_channel.as_deref().is_some_and(|f| f != channel) {
            return false;
        }
        let mapped = self.mapped_source(&channel);
        let file = self.mapped_file(&channel);
        if mapped.is_none() && file.is_none() && matches!(self.settings.device, DeviceConfig::None) {
            // without a tuner only mapped channels exist
            return false;
        }
        let dongle = mapped.is_none() && file.is_none() && matches!(self.settings.device, DeviceConfig::Dtr100);
        if self.channel.as_deref() == Some(channel.as_str())
            && (self.device_running || self.eti_input.is_some() || (dongle && self.dtr100.is_some()))
        {
            return true;
        }
        // (0: a virtual channel has none)
        let freq = channel_frequency(&channel).unwrap_or(0);
        let mhz = view::khz(freq).map(|f| format!(" ({:.3} MHz)", f as f64 / 1000.0)).unwrap_or_default();
        log::info!("tuning to {channel}{mhz}");
        self.observe_fig_cache();
        for k in self.decoding.drain() {
            self.rx.send(RxCommand::StopService(k));
        }
        self.audio.clear();
        self.services.clear();
        self.journaline.clear();
        self.tpeg.clear();
        self.dyn_labels.clear();
        self.gallery.tune(&channel);
        self.spi.clear_session();
        self.channel = Some(channel.clone());
        self.frequency = freq;
        self.tuned_at = Instant::now();
        self.eti_input = None;
        if !dongle {
            // (the dongle lets go: nothing of it may reach the receiver)
            if let Some(d) = &self.dtr100 {
                d.tune(None);
            }
        }
        if dongle {
            // the dongle demodulates; its FIC and sub-channel come like a stream
            if self.device_running {
                self.device.stop();
                self.device_running = false;
            }
            if self.input != self.settings.device {
                self.device = open_device(&self.settings.device, self.settings.ppm);
                self.input = self.settings.device.clone();
            }
            self.rx.set_eti_mode(true);
            let eti = self.rx.eti.clone();
            let d = self.dtr100.get_or_insert_with(|| Dtr100Input::start(eti));
            d.set_stream(None);
            d.tune(Some(freq));
        } else if let Some(src) = mapped {
            // The stream replaces the tuner on this channel. A tuner on USB goes
            // on with its samples unused: closed and opened again at every change
            // between a stream and the air (a scan with many streams does that
            // dozens of times an hour), a cheap stick hung after a few hundred.
            if self.device_running {
                if keeps_running(&self.input) {
                    self.samples_off.store(true, Ordering::Relaxed);
                } else {
                    self.device.stop();
                    self.device_running = false;
                }
            }
            log::info!("{channel} from {} stream {}:{}", if src.edi { "EDI" } else { "ETI" }, src.host, src.port);
            self.rx.set_eti_mode(true);
            self.eti_input = Some(EtiInput::start(src, self.rx.eti.clone(), Duration::from_millis(self.settings.eti_delay_ms as u64)));
        } else {
            self.rx.set_eti_mode(false);
            self.samples_off.store(false, Ordering::Relaxed);
            // a recording mapped to the channel replaces the tuner (in a loop)
            let want = match &file {
                Some(path) => DeviceConfig::RawFile { path: path.clone(), looping: true },
                None => self.settings.device.clone(),
            };
            if want != self.input {
                if self.device_running {
                    self.device.stop();
                    self.device_running = false;
                }
                if let Some(path) = &file {
                    log::info!("{channel} from recording {path}");
                }
                self.device = open_device(&want, self.settings.ppm);
                self.input = want;
                self.device_error = None;
            }
            if self.device_running {
                if let Err(e) = self.device.tune(freq * 1000) {
                    log::warn!("retune failed ({e}), restarting device");
                    self.device.stop();
                    self.start_device(freq);
                }
            } else {
                self.start_device(freq);
            }
            self.apply_gain_ceiling();
        }
        self.rx.queue.reset();
        self.awaiting_retune = true;
        self.ensemble = Arc::new(Ensemble::default());
        self.labels = Arc::new(LongLabels::new());
        self.ensemble_msg = None;
        self.tii_codes.clear();
        self.dx_noted.clear();
        self.tii = json!({"type": "tii", "codes": []});
        self.tii_admin = None;
        self.signal = SignalInfo::default();
        self.data_progress.clear();
        self.hub.broadcast_main(text(&self.data_progress_json()));
        if self.scan.as_ref().map(|s| !s.silent).unwrap_or(true) {
            self.settings.last_channel = Some(channel);
            self.settings_dirty = true;
        }
        self.broadcast_state();
        let m = self.ensemble_message();
        self.hub.broadcast_main(m);
        self.hub.broadcast_main(text(&self.tii));
        true
    }

    /// RadioVIS follows the services listeners have selected.
    pub(super) fn update_vis(&mut self) {
        let mut want: Vec<(ServiceKey, radiovis::Bearer)> = Vec::new();
        if self.settings.internet && self.settings.radio_vis && self.scan.is_none() {
            if let Some(eid) = self.ensemble.eid {
                let mut keys: Vec<ServiceKey> = self.hub.wanted_services(0).into_iter().map(|(k, _, _)| k).collect();
                keys.sort_by_key(|k| (k.sid, k.scids));
                for k in keys {
                    let Some(s) = self.ensemble.services.get(&k.sid).filter(|s| s.is_audio() && !s.is_data) else { continue };
                    let Some(ecc) = s.ecc.or(self.ensemble.ecc) else { continue };
                    want.push((k, radiovis::Bearer { sid: k.sid, ecc, eid, scids: k.scids }));
                }
            }
        }
        if want != self.vis_wanted {
            if let Some(v) = &self.radiovis {
                v.want(want.clone());
            }
            self.vis_wanted = want;
        }
    }

    pub(super) fn update_decoding(&mut self) {
        self.update_speaker();
        self.update_side_decoding();
        self.update_vis();
        // (RadioDNS of the stations listened to only: a station chosen now gets its own)
        if self.settings.radiodns_playing_only {
            self.request_radiodns();
        }
        // the spectrum view, also during a scan (it stayed still when opened
        // after the scan began); also while a DX recording keeps it: dxrec.rs
        let spectrum = self.hub.any(|c| c.subs.spectrum && c.on_main()) || self.dxrec_recording();
        if spectrum != self.spectrum_on {
            self.spectrum_on = spectrum;
            self.rx.send(RxCommand::Spectrum(spectrum));
        }
        let wanted = self.hub.wanted_services(0);
        self.wants = wanted.iter().map(|(k, o, p)| (*k, (*o, *p))).collect();
        let mut keys: Vec<ServiceKey> = Vec::new();
        if let Some(m) = self.main_service {
            if self.ensemble.services.contains_key(&m.sid) {
                keys.push(m);
            }
        }
        for (k, _, _) in &wanted {
            if !keys.contains(k) && self.ensemble.services.contains_key(&k.sid) {
                keys.push(*k);
            }
        }
        // the dongle streams one sub-channel: one station for everybody
        let single = self.dongle_active();
        keys.truncate(if single { 1 } else { self.settings.max_services.max(1) });
        // (the streams' own limit: settings.streams, icy.rs)
        for k in self.stream_keys().collect::<Vec<_>>() {
            if !keys.contains(&k) && !single && self.ensemble.services.contains_key(&k.sid) {
                keys.push(k);
            }
        }
        // monitoring: the sound of every station (monitor.rs)
        if self.settings.monitor_all && !single {
            for s in self.ensemble.services.values().filter(|s| s.is_audio()) {
                let k = ServiceKey { sid: s.sid, scids: 0 };
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
        }
        if let Some(d) = self.dtr100.as_ref().filter(|_| single) {
            let first = if self.scan.is_some() { self.clips.keys().next().copied() } else { keys.first().copied() };
            d.set_stream(first.and_then(|k| self.dongle_stream(k)));
        }
        if single {
            self.update_dongle_data();
        }
        let set: HashSet<ServiceKey> = keys.into_iter().collect();
        if self.scan.is_some() {
            // no audio decoding while scanning, but for the stations recorded
            // for the server map (radio/clips.rs)
            let clips: HashSet<ServiceKey> = self.clips.keys().copied().collect();
            for k in self.decoding.difference(&clips).copied().collect::<Vec<_>>() {
                self.rx.send(RxCommand::StopService(k));
                self.last_audio.remove(&k);
            }
            for k in clips.difference(&self.decoding).copied().collect::<Vec<_>>() {
                self.rx.send(RxCommand::StartService(k));
            }
            self.decoding = clips;
            return;
        }
        for k in set.difference(&self.decoding).copied().collect::<Vec<_>>() {
            self.rx.send(RxCommand::StartService(k));
        }
        for k in self.decoding.difference(&set).copied().collect::<Vec<_>>() {
            self.rx.send(RxCommand::StopService(k));
            self.audio.remove(&k);
            self.last_audio.remove(&k);
        }
        self.decoding = set;
        // a listener whose station is not decoded hears why, once (it would
        // only be silence)
        let left_out: HashSet<(u64, ServiceKey)> = self
            .hub
            .listeners(0)
            .into_iter()
            .filter(|(_, k)| !self.decoding.contains(k) && self.ensemble.services.contains_key(&k.sid))
            .collect();
        for &(client, _) in left_out.difference(&self.told_not_decoded) {
            self.notice(client, "warning", "station_not_decoded");
        }
        self.told_not_decoded = left_out;
        let mut rec = self.hub.recorded_services(0);
        if let Some(ch) = self.channel.as_deref() {
            for sid in crate::rawaudio::RAW.wanted(ch) {
                let k = ServiceKey { sid, scids: 0 };
                if self.decoding.contains(&k) && !rec.contains(&k) {
                    rec.push(k);
                }
            }
        }
        for k in rec.iter().filter(|k| !self.recording.contains(k)) {
            self.rx.send(RxCommand::RecordEncoded(*k, true));
        }
        for k in self.recording.iter().filter(|k| !rec.contains(k)) {
            self.rx.send(RxCommand::RecordEncoded(*k, false));
        }
        self.recording = rec;
    }

    /// Every 5 s: input the receiver had to throw away because it fell behind
    /// (samples from the tuner, frames from the DTR-100). Listeners hear gaps
    /// then and the signal looks worse than it is: the log and the interface say so.
    pub(super) fn check_overload(&mut self) {
        let o = &mut self.overload;
        if o.at.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
            return;
        }
        let first = o.at.is_none();
        o.at = Some(Instant::now());
        let q = &self.rx.queue;
        let (pushed, dropped) = (q.pushed.load(Ordering::Relaxed), q.dropped.load(Ordering::Relaxed));
        let frames = self.dtr100.as_ref().map(|d| d.status().dropped).unwrap_or(0);
        let (dp, dd, df) = (pushed.saturating_sub(o.pushed), dropped.saturating_sub(o.dropped), frames.saturating_sub(o.frames));
        (o.pushed, o.dropped, o.frames) = (pushed, dropped, frames);
        let sample = o.sampler.sample();
        if first {
            return;
        }
        // (5 s of the DTR-100 are about 208 frames of 24 ms)
        let lost = if dd > 0 { 100.0 * dd as f32 / (dp + dd) as f32 } else { (100.0 * df as f32 / 208.0).min(100.0) };
        let was = o.active();
        if lost >= 0.5 {
            o.since = Some(Instant::now());
            o.lost = lost;
            o.cpu = sample.threads.iter().find(|t| t.name == "dab-receiver").map(|t| t.cpu);
            if o.logged.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
                o.logged = Some(Instant::now());
                let cpu = o.cpu.map(|c| format!(", the receiver thread takes {c:.0}% of a processor")).unwrap_or_default();
                log::warn!("this computer cannot keep up with the receiver: {lost:.1}% of the input lost in the last 5 s{cpu}");
            }
        }
        if was != o.active() {
            if !o.active() {
                log::info!("the receiver keeps up again");
            }
            self.broadcast_state();
        }
    }

    /// The DTR-100 tunes the current channel (not a stream or recording mapped to it).
    pub(super) fn dongle_active(&self) -> bool {
        self.dtr100.is_some() && self.eti_input.is_none() && matches!(self.input, DeviceConfig::Dtr100)
    }

    /// What the dongle has to stream for a service: its audio sub-channel.
    fn dongle_stream(&self, key: ServiceKey) -> Option<dtr100input::Stream> {
        let svc = self.ensemble.services.get(&key.sid)?;
        let c = svc.components.iter().find(|c| c.scids == Some(key.scids) || (key.scids == 0 && c.primary)).or_else(|| svc.primary())?;
        if !c.is_audio() {
            return None;
        }
        let id = c.subch_id?;
        let sub = self.ensemble.subchannels.get(&id)?;
        (sub.bitrate > 0).then_some(dtr100input::Stream { subch: id, bitrate: sub.bitrate, dabplus: c.is_dabplus() })
    }

    /// The dongle streams the ensemble's SPI (logos, programme information)
    /// next to the audio until its carousel came whole (10 minutes at most),
    /// then not for a day: with it the chip has the smaller audio buffer.
    pub(super) fn update_dongle_data(&mut self) {
        let data = self.dongle_data();
        if let Some(d) = self.dtr100.as_ref() {
            d.set_data(data);
        }
    }

    fn dongle_data(&mut self) -> Option<dtr100input::Stream> {
        if !self.settings.spi || !self.dongle_active() || self.scan.is_some() {
            return None;
        }
        let eid = self.ensemble.eid?;
        if self.dongle_spi_done.get(&eid).is_some_and(|t| t.elapsed() < DONGLE_SPI_AGAIN) {
            return None;
        }
        // the packet mode SPI component (up to 64 kbit/s) and its sub-channel
        let spi = |c: &&magicdab_dab::ensemble::Component| c.tmid == 3 && c.user_apps.iter().any(|u| u.ua_type == 0x007);
        let (sid, scid, sub) = self.ensemble.services.values().find_map(|s| {
            s.components.iter().filter(spi).find_map(|c| {
                let sub = self.ensemble.subchannels.get(&c.subch_id?).filter(|sub| (1..=64).contains(&sub.bitrate))?;
                Some((s.sid, c.scid?, sub))
            })
        })?;
        let stream = dtr100input::Stream { subch: sub.id, bitrate: sub.bitrate, dabplus: false };
        // (the time counts while the dongle plays: SPI streams only next to audio)
        if self.dtr100.as_ref().is_none_or(|d| d.status().subchannel.is_none()) {
            return Some(stream);
        }
        let since = match self.dongle_spi {
            Some((e, t)) if e == eid => t,
            _ => {
                self.dongle_spi = Some((eid, Instant::now()));
                Instant::now()
            }
        };
        let whole = self.data_progress.get(&(sid, scid)).is_some_and(|(_, p, _, _)| p.objects > 0 && p.objects_done == p.objects);
        if whole || since.elapsed() >= DONGLE_SPI_MAX {
            log::info!(
                "DTR-100: SPI of {:04X} {} after {} s; next time in a day",
                eid,
                if whole { "complete" } else { "not complete, given up" },
                since.elapsed().as_secs()
            );
            self.dongle_spi_done.insert(eid, Instant::now());
            self.dongle_spi = None;
            return None;
        }
        Some(stream)
    }
}

/// How long the dongle collects an ensemble's SPI at most, and when again.
const DONGLE_SPI_MAX: Duration = Duration::from_secs(600);
const DONGLE_SPI_AGAIN: Duration = Duration::from_secs(24 * 3600);

/// A tuner on USB is not closed for a channel from a stream (radio/device.rs):
/// rtl_tcp is, its samples would cross the network for nothing.
fn keeps_running(input: &DeviceConfig) -> bool {
    matches!(input, DeviceConfig::RtlSdr { .. } | DeviceConfig::HackRf { .. } | DeviceConfig::Soapy { .. })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtl_tcp_with_a_tuner_tunes() {
        let far = DeviceConfig::RtlTcp { host: "192.168.1.10".into(), port: 1234 };
        let here = DeviceConfig::RtlTcp { host: "127.0.0.1".into(), port: 1234 };
        // (before the server answered, and with a tuner in its header)
        assert!(!tcp_single_mux(&far, None));
        assert!(!tcp_single_mux(&far, Some(true)));
        // no tuner: one multiplex
        assert!(tcp_single_mux(&far, Some(false)));
        // rtl_tcp on this machine and other inputs tune
        assert!(!tcp_single_mux(&here, Some(false)));
        assert!(!tcp_single_mux(&DeviceConfig::default(), Some(false)));
    }
}
