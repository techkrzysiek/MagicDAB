//! Band scans: the full scan, the silent one in the background and the DX scan, with its
//! results (CSV).

use super::*;
use rand::seq::SliceRandom;

/// TII results a complete multiplex waits for: a code is told from the second.
const TII_RESULTS: u32 = 2;
/// A channel whose last LOCAL_SCANS scans all found a multiplex at LOCAL_SNR_DB
/// or more holds a strong local: nothing from afar comes through on it, so the
/// background and DX scans visit it only every LOCAL_EVERY-th pass (the station
/// list and the server map still get it), and spend the time on the others.
const LOCAL_SCANS: usize = 3;
const LOCAL_SNR_DB: f32 = 20.0;
const LOCAL_EVERY: u64 = 3;

/// The channels of one pass of a background or DX scan: every channel once, in
/// a new random order each pass (a scan cut short by a listener no longer
/// always leaves the top of the band out, and the channel after a strong
/// local is not always the one tuned while the gain recovers), the strong
/// locals left out unless `with_locals` (or unless there is nothing else).
fn pass_order<R: rand::Rng + ?Sized>(pool: &[String], local: impl Fn(&str) -> bool, with_locals: bool, rng: &mut R) -> Vec<String> {
    let mut order: Vec<String> = pool.iter().filter(|c| with_locals || !local(c)).cloned().collect();
    if order.is_empty() {
        order = pool.to_vec();
    }
    order.shuffle(rng);
    order
}

/// The last scans of a channel (their SNR, 0 for nothing found) say a strong local.
fn is_local(history: &[f32]) -> bool {
    history.len() >= LOCAL_SCANS && history.iter().all(|&snr| snr >= LOCAL_SNR_DB)
}

impl Radio {
    /// The channels of the next pass of a background or DX scan.
    fn new_pass(&mut self, pool: &[String]) -> Vec<String> {
        let with_locals = self.scan_passes % LOCAL_EVERY == 0;
        self.scan_passes += 1;
        let history = &self.channel_snr;
        pass_order(pool, |c| history.get(c).is_some_and(|h| is_local(h)), with_locals, &mut rand::rng())
    }

    /// What a scan found on a channel (the SNR, 0 for nothing).
    fn note_channel_snr(&mut self, channel: String, snr: f32) {
        let h = self.channel_snr.entry(channel).or_default();
        h.push(snr);
        if h.len() > LOCAL_SCANS {
            h.remove(0);
        }
    }

    pub(super) fn start_scan(&mut self, silent: bool) {
        self.start_scan_with(silent, None, None, Vec::new());
    }

    /// `only`: the channels a listener may tune to (empty: no limit). False
    /// when no scan was started.
    /// A scan started by the admin or with the tuning password, and a client
    /// with neither: it may not stop the scan nor tune away from it.
    pub(super) fn scan_guarded(&self, client: u64) -> bool {
        self.scan.as_ref().is_some_and(|s| s.privileged) && !self.hub.may_tune(client)
    }

    pub(super) fn start_scan_with(
        &mut self,
        silent: bool,
        dx: Option<DxScan>,
        channels_override: Option<Vec<String>>,
        only: Vec<String>,
    ) -> bool {
        if self.scan.is_some() || self.fixed_channel.is_some() {
            return false;
        }
        // (a tuner that does not open: the scan would find nothing, and say so)
        if self.device_error.is_some() && !self.device_running && self.eti_input.is_none() && self.dtr100.is_none() {
            log::info!("band scan not started: the input device does not work");
            return false;
        }
        let mut channels: Vec<String> = if let Some(c) = channels_override.filter(|c| !c.is_empty()) {
            c
        } else if self.settings.scan_channels.is_empty() {
            magicdab_dab::consts::channels(self.settings.cable_channels).iter().map(|(n, _)| n.to_string()).collect()
        } else {
            // (a list saved before 10N, 11N and 12N were dropped may still name
            // them; the cable channels go with their setting, also onto a saved list)
            let cable = self.settings.cable_channels;
            let mut list: Vec<String> = self
                .settings
                .scan_channels
                .iter()
                .filter(|c| magicdab_dab::consts::channel_frequency(c).is_some() && (cable || !magicdab_dab::consts::is_cable(c)))
                .cloned()
                .collect();
            if cable {
                for (n, _) in magicdab_dab::consts::CABLE {
                    if !list.iter().any(|c| c.eq_ignore_ascii_case(n)) {
                        list.push(n.to_string());
                    }
                }
            }
            list
        };
        // (a virtual channel is not on the air: a band scan takes those with a stream,
        // as it takes a stream on a channel of the band; a DX scan none)
        channels.retain(|c| !is_virtual(c));
        if dx.is_none() {
            channels.extend(self.settings.channels().iter().filter(|(n, _)| is_virtual(n)).map(|(n, _)| n.to_string()));
        }
        if matches!(self.settings.device, DeviceConfig::None) {
            channels = self.mapped_channels();
            if channels.is_empty() {
                return false;
            }
        }
        if let DeviceConfig::RawFile { .. } = self.settings.device {
            // a recording only contains one channel
            let ch = self
                .device
                .status()
                .frequency
                .checked_div(1000)
                .and_then(magicdab_dab::consts::channel_name)
                .map(|c| c.to_string())
                .or_else(|| self.channel.clone());
            channels = ch.into_iter().collect();
            if channels.is_empty() {
                return false;
            }
        }
        // a listener scans only the channels they may tune to
        if !only.is_empty() {
            channels.retain(|c| crate::access::channel_allowed(&only, c));
        }
        if channels.is_empty() {
            return false;
        }
        // a background or DX scan over the air: passes in a new order, most of
        // them without the strong locals
        let over_air = !matches!(self.settings.device, DeviceConfig::RawFile { .. } | DeviceConfig::None);
        let pool = ((silent || dx.is_some()) && over_air).then(|| channels.clone());
        let mut left_out = 0;
        if let Some(p) = &pool {
            channels = self.new_pass(p);
            left_out = p.len() - channels.len();
        }
        log::info!(
            "{} started ({} channels{}{})",
            if dx.is_some() { "DX scan" } else { "band scan" },
            channels.len(),
            if silent { ", background" } else { "" },
            if left_out > 0 { format!(", strong local channels left for a later pass: {left_out}") } else { String::new() }
        );
        let return_to = self.channel.clone().map(|c| (c, self.main_service));
        self.scan = Some(BandScan {
            channels,
            index: 0,
            pool,
            phase: ScanPhase::Settle,
            since: Instant::now(),
            found: 0,
            stations: HashSet::new(),
            silent,
            return_to,
            tii: Vec::new(),
            tii_results: 0,
            dx,
            other_gain: false,
            gain_ladder: None,
            gain_tried: None,
            seen_signal: false,
            started: now(),
            report: Vec::new(),
            found_here: Vec::new(),
            privileged: false,
        });
        self.update_decoding();
        let first = self.scan.as_ref().unwrap().channels[0].clone();
        self.channel = None;
        self.tune(&first);
        true
    }

    pub(super) fn stop_scan(&mut self) {
        let Some(scan) = self.scan.take() else { return };
        // (clips of a scan cut short are not finished)
        self.clips.clear();
        if scan.dx.is_none() && scan.index >= scan.channels.len() {
            // the whole band: what each channel gave, received on air (in the
            // order of the band, whatever the order of the pass)
            let mut channels: Vec<Value> = scan
                .report
                .into_iter()
                .filter(|c| {
                    c["channel"]
                        .as_str()
                        .is_some_and(|ch| crate::servermap::source(&self.settings, ch) == "air" && !magicdab_dab::consts::is_cable(ch))
                })
                .collect();
            channels.sort_by_key(|c| c["channel"].as_str().and_then(magicdab_dab::consts::channel_frequency));
            if !channels.is_empty() {
                self.server_map.send_scan(json!({"started": scan.started, "finished": now(), "channels": channels}));
            }
        }
        if scan.dx.is_some() {
            log::info!("DX scan stopped: {} results", self.dx_results.len());
            self.save_dx_logs(scan.started);
            self.save_dx_results();
        } else {
            // (cut short: a listener tuned, the scan was stopped; a background pass
            // leaves the strong locals out, which the count alone did not say)
            let left_out = scan.pool.as_ref().map_or(0, |p| p.len().saturating_sub(scan.channels.len()));
            log::info!(
                "band scan {}: {} ensemble{}{}",
                if scan.index >= scan.channels.len() {
                    "finished".to_string()
                } else {
                    format!("stopped after {} of {} channels", scan.index, scan.channels.len())
                },
                scan.found,
                if scan.found == 1 { "" } else { "s" },
                if left_out > 0 { format!(" (strong local channels not scanned in this pass: {left_out})") } else { String::new() }
            );
            self.service_list.save(&self.data_dir);
            self.hub.broadcast_all(text(&self.service_list_json()));
            // (logos of stations new to the list)
            self.logos_dirty = true;
            self.logos_changed = Some(Instant::now());
        }
        // back where it was; but from an empty channel and with no station
        // chosen (the first scan of a new installation) to the strongest
        // multiplex found, not to silence
        let return_to = scan.return_to.map(|(ch, svc)| {
            let empty = svc.is_none() && !self.service_list.ensembles.iter().any(|e| e.channel == ch);
            let best = self.service_list.ensembles.iter().max_by(|a, b| a.snr.total_cmp(&b.snr)).map(|e| e.channel.clone());
            match best.filter(|_| empty && scan.dx.is_none()) {
                Some(b) => (b, None),
                None => (ch, svc),
            }
        });
        if let Some((ch, svc)) = return_to {
            self.channel = None;
            if !self.tune(&ch) {
                // (its stream went meanwhile)
                let first = self.first_channel();
                self.tune(&first);
            }
            self.main_service = svc;
            if let Some(k) = svc {
                for id in self.hub.ids_in(0) {
                    self.hub.update(id, |c| c.service = Some(k));
                }
                self.hub.broadcast_main(text(&json!({"type": "select", "sid": k.sid, "scids": k.scids, "reason": "scan"})));
            }
        }
        self.update_decoding();
        self.broadcast_state();
    }

    pub(super) fn scan_step(&mut self) {
        let (no_signal, no_sync) = self.scan_patience();
        let Some(scan) = self.scan.as_mut() else { return };
        let elapsed = scan.since.elapsed();
        let mut next = false;
        // nothing at this gain: try the channel at another one before moving on
        let mut other_gain = false;
        scan.seen_signal |= self.signal.signal;
        match scan.phase {
            ScanPhase::Settle => {
                if elapsed > Duration::from_millis(400) {
                    scan.phase = ScanPhase::Wait;
                    scan.since = Instant::now();
                }
            }
            ScanPhase::Hold => {
                if !self.holds_scan() {
                    next = true;
                }
            }
            ScanPhase::Clips => {
                if self.clips_done(elapsed) {
                    self.clips_finish();
                    next = true;
                }
            }
            ScanPhase::Wait if scan.dx.is_some() => {
                let dwell = scan.dx.as_ref().unwrap().mode.dwell();
                if let Some(dx) = scan.dx.as_mut() {
                    if self.signal.synced {
                        dx.snr = dx.snr.max(self.signal.snr);
                    }
                }
                let ens = &self.ensemble;
                if !self.signal.signal && elapsed > no_signal {
                    other_gain = true;
                } else if !self.signal.synced && elapsed > dwell.max(no_sync.max(Duration::from_secs(5))) {
                    log::debug!("scan: {} signal without sync", scan.channels[scan.index]);
                    other_gain = true;
                } else if elapsed >= dwell && ens.eid.is_some() && ens.label.is_some() {
                    let rows = self.dx_rows();
                    let n = rows.len();
                    self.dx_results.extend(rows);
                    if self.dx_results.len() > 5000 {
                        let drop = self.dx_results.len() - 5000;
                        self.dx_results.drain(..drop);
                    }
                    self.dx_dirty = true;
                    let scan = self.scan.as_mut().unwrap();
                    scan.found += (n > 0) as usize;
                    next = true;
                } else if elapsed > dwell + Duration::from_secs(10) {
                    next = true;
                }
            }
            ScanPhase::Wait => {
                let ens = &self.ensemble;
                let complete = ens.eid.is_some()
                    && ens.label.is_some()
                    && !ens.services.is_empty()
                    && ens.services.values().all(|s| s.label.is_some())
                    && self.ensemble_changed.elapsed() > Duration::from_millis(2500);
                // a synced ensemble with FIC errors gets more time to complete its labels
                let weak = self.signal.synced && self.signal.fib_error_rate > 0.01;
                let mixed = self.signal.interference || !self.signal.cochannel.is_empty();
                if (!self.signal.signal && elapsed > no_signal) || (!self.signal.synced && elapsed > no_sync) {
                    other_gain = true;
                } else if mixed && elapsed > Duration::from_millis(7000) {
                    // (two multiplexes on the channel: what is read is of neither)
                    log::info!("scan: {} a second multiplex on the channel, nothing recorded", scan.channels[scan.index]);
                    next = true;
                } else if complete
                    && elapsed > Duration::from_millis(3000)
                    // (over the air its TII too: the first result comes about 3 s after the
                    // tuning, a code is told from the second, 1.5 s later)
                    && !(scan.tii_results < TII_RESULTS && self.signal.input == "rf" && elapsed < Duration::from_millis(7000))
                {
                    let ch = scan.channels[scan.index].clone();
                    if scan.other_gain {
                        if let Some(db) = self.device.status().gain_db {
                            self.gain_seek.learn_db(&ch, db);
                        }
                    }
                    let stable = self.dyn_labels.stable(ens);
                    if self.service_list.update(&ch, self.frequency, &stable, self.signal.snr) {
                        log::info!(
                            "scan: {} {} ({} services)",
                            ch,
                            ens.label.as_ref().map(|l| l.text.as_str()).unwrap_or(""),
                            ens.services.len()
                        );
                    }
                    // (joined to the codes heard before: a pass that caught none keeps them)
                    if let Some(eid) = ens.eid {
                        self.service_list.heard(&ch, eid, self.signal.snr, &scan.tii);
                    }
                    scan.found_here.push(json!({
                        "eid": format!("{:04X}", ens.eid.unwrap_or(0)), "ecc": format!("{:02X}", ens.ecc.unwrap_or(0)),
                        "label": ens.label.as_ref().map(|l| l.text.trim().to_string()).unwrap_or_default(),
                        "snr": (self.signal.snr as f64 * 10.0).round() / 10.0, "tii": scan.tii.clone(),
                    }));
                    scan.found += 1;
                    let ecc = ens.ecc.unwrap_or(0);
                    scan.stations.extend(ens.services.values().filter(|s| s.is_audio()).map(|s| (s.ecc.unwrap_or(ecc), s.sid)));
                    next = true;
                    self.observe_changes();
                    // a multiplex never heard here: recorded first (radio/dxrec.rs) and
                    // listened to for its report (radio/newmux.rs)
                    if self.holds_scan() {
                        self.scan.as_mut().unwrap().phase = ScanPhase::Hold;
                        next = false;
                    } else if self.scan.as_ref().is_some_and(|s| s.silent) && self.clips_start(&ch) {
                        // a few stations recorded for the server map (radio/clips.rs)
                        let scan = self.scan.as_mut().unwrap();
                        scan.phase = ScanPhase::Clips;
                        scan.since = Instant::now();
                        next = false;
                    }
                } else if elapsed > Duration::from_secs(if weak { 25 } else { 12 }) {
                    // keep what could be decoded of a weak ensemble
                    let ch = scan.channels[scan.index].clone();
                    let stable = self.dyn_labels.stable(ens);
                    // (counted as found also when the list already had it as it is:
                    // update() says whether the list changed, not whether it was heard)
                    if ens.eid.is_some() && ens.label.is_some() {
                        if self.service_list.update(&ch, self.frequency, &stable, self.signal.snr) {
                            log::info!(
                                "scan: {} {} (incomplete, {} services)",
                                ch,
                                ens.label.as_ref().map(|l| l.text.as_str()).unwrap_or(""),
                                ens.services.len()
                            );
                        }
                        scan.found += 1;
                        let ecc = ens.ecc.unwrap_or(0);
                        scan.stations.extend(ens.services.values().filter(|s| s.is_audio()).map(|s| (s.ecc.unwrap_or(ecc), s.sid)));
                    }
                    if let Some(eid) = ens.eid {
                        self.service_list.heard(&ch, eid, self.signal.snr, &scan.tii);
                    }
                    if let (Some(eid), Some(label)) = (ens.eid, ens.label.as_ref()) {
                        scan.found_here.push(json!({
                            "eid": format!("{eid:04X}"), "ecc": format!("{:02X}", ens.ecc.unwrap_or(0)), "label": label.text.trim(),
                            "snr": (self.signal.snr as f64 * 10.0).round() / 10.0, "tii": scan.tii.clone(),
                        }));
                    }
                    next = true;
                }
            }
        }
        // a multiplex from afar: recorded, the scan waits on it (radio/dxrec.rs)
        let done = self.scan.as_ref().is_some_and(|s| matches!(s.phase, ScanPhase::Wait | ScanPhase::Clips));
        if next && done && self.ensemble.eid.is_some() && self.dxrec_far(&self.scan_heard()) && self.holds_scan() {
            let scan = self.scan.as_mut().unwrap();
            scan.phase = ScanPhase::Hold;
            next = false;
        }
        if other_gain && !self.scan_other_gain() {
            next = true;
        }
        if next {
            // a weak multiplex left without a complete line-up (no synchronisation
            // for long, at another gain neither): its name and the stations that came
            // through still go into the list
            if self.scan.as_ref().is_some_and(|s| s.dx.is_none() && s.found_here.is_empty()) {
                self.scan_keep_partial();
            }
            // the pages see the list grow during the scan, not only at its end
            if self.scan.as_ref().is_some_and(|s| s.dx.is_none() && !s.found_here.is_empty()) {
                self.hub.broadcast_all(text(&self.service_list_json()));
            }
            // a band scan looked at the channel: what it did not find there
            // missed once more, and what is gone for a day leaves the list
            if let Some(s) = self.scan.as_ref().filter(|s| s.dx.is_none()) {
                let ch = s.channels[s.index].clone();
                let eids: Vec<u16> =
                    s.found_here.iter().filter_map(|f| f["eid"].as_str().and_then(|e| u16::from_str_radix(e, 16).ok())).collect();
                self.service_list.scanned(&ch, &eids);
                for e in self.service_list.prune_gone(now()) {
                    log::info!(
                        "{} {} ({:02X}{:04X}) left the station list: not received for {} h",
                        e.channel,
                        e.label.trim(),
                        e.ecc,
                        e.eid,
                        (now() - e.last_seen) / 3600
                    );
                }
            }
            // (what the channel gave: the strong locals are left out of later passes)
            if let Some(s) = self.scan.as_ref() {
                let best = match s.dx.as_ref() {
                    Some(dx) if self.ensemble.eid.is_some() && dx.snr.is_finite() => dx.snr,
                    Some(_) => 0.0,
                    None => s.found_here.iter().filter_map(|f| f["snr"].as_f64()).fold(0.0, f64::max) as f32,
                };
                let ch = s.channels[s.index].clone();
                self.note_channel_snr(ch, best);
            }
            let scan = self.scan.as_mut().unwrap();
            let found = std::mem::take(&mut scan.found_here);
            scan.report.push(json!({"channel": scan.channels[scan.index], "found": found}));
            scan.index += 1;
            scan.other_gain = false;
            scan.gain_ladder = None;
            scan.gain_tried = None;
            scan.seen_signal = false;
            scan.tii.clear();
            scan.tii_results = 0;
            if let Some(dx) = scan.dx.as_mut() {
                dx.tii.clear();
                dx.snr = f32::NEG_INFINITY;
            }
            if scan.index >= scan.channels.len() {
                let again = match scan.dx.as_mut() {
                    Some(dx) => {
                        dx.cycle += 1;
                        dx.cycles == 0 || dx.cycle < dx.cycles
                    }
                    None => false,
                };
                if !again {
                    self.stop_scan();
                    return;
                }
                scan.index = 0;
                let started = scan.started;
                let pool = scan.pool.clone();
                self.save_dx_logs(started);
                if let Some(p) = pool {
                    let order = self.new_pass(&p);
                    self.scan.as_mut().unwrap().channels = order;
                }
            }
            let scan = self.scan.as_mut().unwrap();
            scan.phase = ScanPhase::Settle;
            scan.since = Instant::now();
            let ch = scan.channels[scan.index].clone();
            self.tune(&ch);
            self.broadcast_state();
        }
    }

    /// The multiplex of the channel being left, when its name and at least one
    /// station came through: into the list as an incomplete one, counted as found.
    fn scan_keep_partial(&mut self) {
        if self.signal_mixed() {
            return;
        }
        let ens = self.ensemble.clone();
        let (Some(eid), Some(label)) = (ens.eid, ens.label.as_ref()) else { return };
        if !ens.services.values().any(|s| s.is_audio() && s.label.is_some()) {
            return;
        }
        let Some(scan) = self.scan.as_mut() else { return };
        let ch = scan.channels[scan.index].clone();
        let stable = self.dyn_labels.stable(&ens);
        if !self.service_list.update(&ch, self.frequency, &stable, self.signal.snr)
            && !self.service_list.ensembles.iter().any(|e| e.channel == ch && e.eid == eid)
        {
            return;
        }
        log::info!("scan: {} {} (weak, {} services)", ch, label.text.trim(), ens.services.len());
        self.service_list.heard(&ch, eid, self.signal.snr, &scan.tii);
        scan.found += 1;
        let ecc = ens.ecc.unwrap_or(0);
        scan.stations.extend(ens.services.values().filter(|s| s.is_audio()).map(|s| (s.ecc.unwrap_or(ecc), s.sid)));
        scan.found_here.push(json!({
            "eid": format!("{eid:04X}"), "ecc": format!("{ecc:02X}"), "label": label.text.trim(),
            "snr": (self.signal.snr as f64 * 10.0).round() / 10.0, "tii": scan.tii.clone(),
        }));
    }

    /// The TII codes heard on the channel being scanned.
    fn scan_heard(&self) -> Vec<(u8, u8)> {
        let Some(scan) = self.scan.as_ref() else { return Vec::new() };
        scan.tii
            .iter()
            .filter_map(|c| {
                let (m, s) = c.split_once('-')?;
                Some((m.parse().ok()?, s.parse().ok()?))
            })
            .collect()
    }

    /// The next try of a scanned channel at another gain, while there are
    /// gains left (scan_gain_ladder): higher ones for a weak multiplex, as long as
    /// the gain control got up to them (else the tuner is overloaded there),
    /// then, if a DAB signal showed at all, lower ones (a strong neighbouring
    /// multiplex may overload the tuner). False when none is left.
    /// How long a channel may stay without signal, and without
    /// synchronisation, before the scan moves on. A tuner sends samples at
    /// once; a DTR-100 sends nothing before it locked, and its own tuning
    /// takes 1 s on a clean channel but up to 8 s next to a strong one (and
    /// on some multiplexes), so the scan waits for its result (at most 15 s,
    /// a dongle that hangs), and once locked (5B here locked after 6 s) time
    /// for its frames and FIC.
    fn scan_patience(&self) -> (Duration, Duration) {
        let (no_signal, no_sync) = (Duration::from_millis(1500), Duration::from_millis(4000));
        let Some(d) = self.dtr100.as_ref().filter(|_| self.dongle_active()) else { return (no_signal, no_sync) };
        let st = d.status();
        let khz = self.frequency;
        match (st.tried, st.locked) {
            // (locked, maybe late: the frames and the FIC get their time from
            // then on, counted from the tuning here)
            (Some(t), Some(l)) if t == khz && l == khz => (Duration::from_secs(15), Duration::from_secs(17)),
            // (tried and nothing there: the next channel)
            (Some(t), _) if t == khz => (Duration::ZERO, no_sync),
            _ => (Duration::from_secs(15), Duration::from_secs(17)),
        }
    }

    fn scan_other_gain(&mut self) -> bool {
        if !self.gain_seek_active() || !self.device_running {
            return false;
        }
        let status = self.device.status();
        let Some(scan) = self.scan.as_mut() else { return false };
        if status.gains.is_empty() {
            return false;
        }
        let current = status.gain_index.unwrap_or(0).min(status.gains.len() - 1);
        let ladder = scan.gain_ladder.get_or_insert_with(|| scan_gain_ladder(&status.gains, current));
        // (overload: the try before stayed below its ceiling, higher ones would too)
        if let Some(tried) = scan.gain_tried {
            if current < tried {
                ladder.retain(|&i| i < current);
            }
        }
        // (no DAB signal at any gain up to here: nothing to find lower down)
        if !scan.seen_signal {
            ladder.retain(|&i| i > current);
        }
        if ladder.is_empty() {
            return false;
        }
        let i = ladder.remove(0);
        log::debug!("scan: {} again at {:.1} dB", scan.channels[scan.index], status.gains[i]);
        scan.other_gain = true;
        scan.gain_tried = Some(i);
        scan.phase = ScanPhase::Settle;
        scan.since = Instant::now();
        self.device.set_gain_ceiling(Some(i), true);
        true
    }

    fn dx_rows(&self) -> Vec<DxResult> {
        let Some(scan) = self.scan.as_ref() else { return Vec::new() };
        let Some(dx) = scan.dx.as_ref() else { return Vec::new() };
        let ens = &self.ensemble;
        let eid = ens.eid.unwrap_or(0);
        let ecc = ens.ecc.unwrap_or(0);
        let base = DxResult {
            time: now(),
            channel: scan.channels[scan.index].clone(),
            frequency: self.frequency,
            ueid: format!("{ecc:02X}{eid:04X}"),
            eid,
            label: ens.label.as_ref().map(|l| l.text.clone()).unwrap_or_default(),
            services: ens.services.values().filter(|s| s.is_audio()).count(),
            snr: if dx.snr.is_finite() { r1(dx.snr) } else { 0.0 },
            main: None,
            sub: None,
            level: None,
            location: None,
            lat: None,
            lon: None,
            altitude: None,
            height: None,
            power: None,
            distance: None,
            azimuth: None,
            country: ens.ecc.and_then(|e| magicdab_dab::tables::country(e, (eid >> 12) as u8)).map(|c| c.0.to_string()),
        };
        if dx.tii.is_empty() {
            return vec![base];
        }
        let mut codes: Vec<(&(u8, u8), &f32)> = dx.tii.iter().collect();
        codes.sort_by(|a, b| b.1.total_cmp(a.1));
        codes
            .into_iter()
            .map(|(&(main, sub), &level)| {
                let mut r = base.clone();
                r.main = Some(main);
                r.sub = Some(sub);
                r.level = Some(r1(level));
                if let Some(t) =
                    self.txdb.find(eid, ens.ecc, main, sub, self.frequency, self.settings.location.as_ref().map(|l| (l.lat, l.lon)))
                {
                    r.location = Some(t.location.clone());
                    r.lat = Some(t.lat);
                    r.lon = Some(t.lon);
                    r.altitude = Some(t.altitude);
                    r.height = Some(t.height);
                    r.power = Some(t.power_kw);
                    if let Some(l) = &self.settings.public_location() {
                        let (d, a) = distance_azimuth(l.lat, l.lon, t.lat, t.lon);
                        r.distance = Some((d * 10.0).round() / 10.0);
                        r.azimuth = Some((a * 10.0).round() / 10.0);
                    }
                }
                r
            })
            .collect()
    }

    /// The DX results to data/scanner/dx-results.json (what the scanner's list
    /// shows again after a restart), and the logs of a DX scan running.
    pub(super) fn save_dx_results(&mut self) {
        self.dx_unsaved = false;
        self.dx_saved = Instant::now();
        let dir = self.data_dir.join("scanner");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join(DX_RESULTS);
        let tmp = file.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_vec(&self.dx_results).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &file);
        }
        if let Some(started) = self.scan.as_ref().filter(|s| s.dx.is_some()).map(|s| s.started) {
            self.save_dx_logs(started);
        }
    }

    pub(super) fn dx_json(&self) -> Value {
        json!({"type": "dxResults", "results": self.dx_results})
    }

    /// The DX results as files in data/scanner: the CSV of the day (all results)
    /// and the JSON log of this scan (its results, `started`: when it began).
    fn save_dx_logs(&self, started: i64) {
        if self.dx_results.is_empty() {
            return;
        }
        let dir = self.data_dir.join("scanner");
        let _ = std::fs::create_dir_all(&dir);
        let at = |t: i64| chrono::DateTime::from_timestamp(t, 0).map(crate::localtime::at);
        if let Some(start) = at(started) {
            let log = scan_log_json(&self.dx_results, started, self.settings.location.as_ref(), &|t| {
                at(t).map(|x| x.format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
            });
            let file = dir.join(format!("scan-{}.json", start.format("%Y-%m-%d_%H%M%S")));
            let _ = std::fs::write(file, serde_json::to_vec_pretty(&log).unwrap_or_default());
        }
        let file = dir.join(format!("scan-{}.csv", crate::localtime::now().format("%Y-%m-%d")));
        // (the transmitter's coordinates last: columns of older files keep their places)
        let mut out =
            String::from("time;channel;frequency;ueid;label;services;snr;main;sub;level;location;power;distance;azimuth;lat;lon\n");
        for r in &self.dx_results {
            out.push_str(&format!(
                "{};{};{};{};{};{};{:.1};{};{};{};{};{};{};{};{};{}\n",
                chrono::DateTime::from_timestamp(r.time, 0)
                    .map(|t| crate::localtime::at(t).format("%Y-%m-%d %H:%M:%S").to_string())
                    .unwrap_or_default(),
                r.channel,
                view::khz(r.frequency).map(|f| f.to_string()).unwrap_or_default(),
                r.ueid,
                r.label,
                r.services,
                r.snr,
                r.main.map(|v| v.to_string()).unwrap_or_default(),
                r.sub.map(|v| v.to_string()).unwrap_or_default(),
                r.level.map(|v| format!("{v:.1}")).unwrap_or_default(),
                r.location.clone().unwrap_or_default(),
                r.power.map(|v| v.to_string()).unwrap_or_default(),
                r.distance.map(|v| format!("{v:.1}")).unwrap_or_default(),
                r.azimuth.map(|v| format!("{v:.1}")).unwrap_or_default(),
                r.lat.map(|v| format!("{v:.6}")).unwrap_or_default(),
                r.lon.map(|v| format!("{v:.6}")).unwrap_or_default(),
            ));
        }
        let _ = std::fs::write(file, out);
    }
}

/// File of data/scanner with the DX scanner's list.
const DX_RESULTS: &str = "dx-results.json";

/// The DX scanner's list as it was saved (empty without one).
pub(super) fn load_dx_results(data_dir: &std::path::Path) -> Vec<DxResult> {
    std::fs::read(data_dir.join("scanner").join(DX_RESULTS))
        .ok()
        .and_then(|d| serde_json::from_slice::<Vec<DxResult>>(&d).ok())
        .unwrap_or_default()
}

/// The JSON log of a DX scan: its receptions from `started` on, each with the
/// TII codes found and their transmitters from the list (the layout other DX
/// tools read: per transmitter "txLat"/"txLon", "rx" for the receiver; no
/// coordinates are 0, as there). `time`: local time as text.
fn scan_log_json(results: &[DxResult], started: i64, rx: Option<&crate::config::Location>, time: &dyn Fn(i64) -> String) -> Value {
    let mut tx: Vec<Value> = Vec::new();
    let mut last: Option<(i64, &str, &str)> = None;
    for r in results.iter().filter(|r| r.time >= started) {
        let key = (r.time, r.channel.as_str(), r.ueid.as_str());
        if last != Some(key) {
            last = Some(key);
            tx.push(json!({
                "timestamp": time(r.time), "frequency": view::khz(r.frequency), "ueid": r.ueid, "label": r.label,
                "snr": r.snr, "numServices": r.services, "channel": r.channel, "tii": [],
            }));
        }
        let (Some(main), Some(sub)) = (r.main, r.sub) else { continue };
        if let Some(Value::Array(codes)) = tx.last_mut().map(|t| &mut t["tii"]) {
            codes.push(json!({
                "main": main, "sub": sub, "level": r.level,
                "location": r.location.clone().unwrap_or_default(), "power": r.power.unwrap_or(0.0),
                "txLat": r.lat.unwrap_or(0.0), "txLon": r.lon.unwrap_or(0.0),
                "txAlt": r.altitude.unwrap_or(0.0), "txAntHeight": r.height.unwrap_or(0.0),
                "distance": r.distance, "azimuth": r.azimuth,
            }));
        }
    }
    json!({
        "jsonVersion": 1,
        "application": {"name": "MagicDAB", "version": VERSION},
        "created": time(now()),
        "scanStartTime": time(started),
        "utc": false,
        "data": {"rx": {"lat": rx.map(|l| l.lat), "lon": rx.map(|l| l.lon), "alt": 0}, "tx": tx},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(time: i64, code: Option<(u8, u8)>, location: Option<&str>) -> DxResult {
        DxResult {
            time,
            channel: "11B".into(),
            frequency: 218640,
            ueid: "E01F35".into(),
            eid: 0x1F35,
            label: "Example".into(),
            services: 12,
            snr: 12.8,
            main: code.map(|c| c.0),
            sub: code.map(|c| c.1),
            level: code.map(|_| -3.1),
            location: location.map(str::to_string),
            lat: location.map(|_| 50.5),
            lon: location.map(|_| 20.5),
            altitude: location.map(|_| 420.0),
            height: location.map(|_| 256.0),
            power: location.map(|_| 10.0),
            distance: location.map(|_| 79.9),
            azimuth: location.map(|_| 75.3),
            country: None,
        }
    }

    #[test]
    fn the_dx_list_comes_back_after_a_restart() {
        let dir = std::env::temp_dir().join(format!("magicdab-dx-results-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("scanner")).unwrap();
        let rows = vec![row(1000, Some((7, 1)), Some("Hill A")), row(1100, None, None)];
        std::fs::write(dir.join("scanner").join(DX_RESULTS), serde_json::to_vec(&rows).unwrap()).unwrap();
        let back = load_dx_results(&dir);
        assert_eq!(back.len(), 2);
        assert_eq!((back[0].time, back[0].main, back[0].sub, back[0].location.as_deref()), (1000, Some(7), Some(1), Some("Hill A")));
        assert_eq!((back[1].time, back[1].main), (1100, None));
        // (none saved, or not readable: an empty list)
        std::fs::write(dir.join("scanner").join(DX_RESULTS), b"{broken").unwrap();
        assert!(load_dx_results(&dir).is_empty());
        assert!(load_dx_results(&dir.join("elsewhere")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_scan_log_has_its_receptions_with_their_transmitters() {
        let results = [row(900, None, None), row(1000, Some((7, 1)), Some("Hill A")), row(1000, Some((7, 2)), None), row(1100, None, None)];
        let rx = crate::config::Location { lat: 50.0, lon: 20.0 };
        let log = scan_log_json(&results, 1000, Some(&rx), &|t| format!("t{t}"));
        assert_eq!(log["scanStartTime"], "t1000");
        assert_eq!(log["data"]["rx"], json!({"lat": 50.0, "lon": 20.0, "alt": 0}));
        let tx = log["data"]["tx"].as_array().unwrap();
        // (the reception before the scan is not in it; one entry per reception)
        assert_eq!(tx.len(), 2);
        assert_eq!(tx[0]["timestamp"], "t1000");
        assert_eq!(tx[0]["ueid"], "E01F35");
        assert_eq!(tx[0]["numServices"], 12);
        let codes = tx[0]["tii"].as_array().unwrap();
        assert_eq!(codes.len(), 2);
        assert_eq!(codes[0]["location"], "Hill A");
        assert_eq!(
            (codes[0]["txLat"].as_f64(), codes[0]["txAntHeight"].as_f64(), codes[0]["power"].as_f64()),
            (Some(50.5), Some(256.0), Some(10.0))
        );
        assert_eq!(
            (codes[1]["location"].as_str(), codes[1]["txLat"].as_f64(), codes[1]["distance"].is_null()),
            (Some(""), Some(0.0), true)
        );
        assert_eq!(tx[1]["tii"], json!([]));
    }
}

/// Gains a scan tries a channel at besides its usual one (`from`, a table
/// index): up in steps of about 4 dB to the top, then down in steps of about
/// 6 dB, at most SCAN_GAIN_TRIES of them.
const SCAN_GAIN_TRIES: usize = 8;

fn scan_gain_ladder(gains: &[f32], from: usize) -> Vec<usize> {
    // (in tenths of dB, as the tuner tables have them: no rounding at the steps)
    let tenths: Vec<i32> = gains.iter().map(|g| (g * 10.0).round() as i32).collect();
    let mut up = Vec::new();
    let mut last = tenths[from];
    for (i, &g) in tenths.iter().enumerate().skip(from + 1) {
        if g >= last + 40 || i == tenths.len() - 1 {
            up.push(i);
            last = g;
        }
    }
    let mut down = Vec::new();
    let mut last = tenths[from];
    for (i, &g) in tenths.iter().enumerate().take(from).rev() {
        if g <= last - 60 {
            down.push(i);
            last = g;
        }
    }
    up.into_iter().chain(down).take(SCAN_GAIN_TRIES).collect()
}

#[cfg(test)]
mod gain_ladder_tests {
    use super::scan_gain_ladder;

    #[test]
    fn a_scan_tries_higher_gains_first_then_lower_ones() {
        // the R820T table
        let gains = [
            0.0, 0.9, 1.4, 2.7, 3.7, 7.7, 8.7, 12.5, 14.4, 15.7, 16.6, 19.7, 20.7, 22.9, 25.4, 28.0, 29.7, 32.8, 33.8, 36.4, 37.2, 38.6,
            40.2, 42.1, 43.4, 43.9, 44.5, 48.0, 49.6,
        ];
        let l = scan_gain_ladder(&gains, 22);
        let db: Vec<f32> = l.iter().map(|&i| gains[i]).collect();
        assert_eq!(db, [44.5, 49.6, 33.8, 25.4, 16.6, 8.7, 2.7]);
        // at the top: only lower ones
        assert_eq!(scan_gain_ladder(&gains, 28).iter().map(|&i| gains[i]).next(), Some(43.4));
    }
}

#[cfg(test)]
mod pass_tests {
    use super::*;
    use rand::SeedableRng;

    fn band() -> Vec<String> {
        ["5A", "5B", "5C", "5D", "6A", "11C", "12A", "12B", "12C", "12D"].iter().map(|c| c.to_string()).collect()
    }

    #[test]
    fn a_pass_takes_every_channel_once_in_a_new_order() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        let pool = band();
        let a = pass_order(&pool, |_| false, false, &mut rng);
        let b = pass_order(&pool, |_| false, false, &mut rng);
        for p in [&a, &b] {
            let mut s = p.clone();
            s.sort();
            let mut all = pool.clone();
            all.sort();
            assert_eq!(s, all);
        }
        assert_ne!(a, b);
        assert_ne!(a, pool);
    }

    #[test]
    fn strong_locals_only_on_their_pass_and_when_nothing_else_is_left() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(1);
        let pool = band();
        let local = |c: &str| c == "11C" || c == "12A";
        let without = pass_order(&pool, local, false, &mut rng);
        assert_eq!(without.len(), 8);
        assert!(!without.iter().any(|c| local(c)));
        assert_eq!(pass_order(&pool, local, true, &mut rng).len(), 10);
        // (only locals chosen: they are scanned)
        let only: Vec<String> = vec!["11C".into(), "12A".into()];
        assert_eq!(pass_order(&only, local, false, &mut rng).len(), 2);
    }

    #[test]
    fn a_local_is_strong_in_its_last_three_scans() {
        assert!(!is_local(&[25.0, 27.0]));
        assert!(is_local(&[25.0, 27.0, 20.0]));
        assert!(!is_local(&[25.0, 0.0, 26.0]));
        assert!(!is_local(&[19.9, 30.0, 30.0]));
    }
}
