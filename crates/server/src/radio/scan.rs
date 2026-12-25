//! The scanner: through the channels once or again and again, by hand or in the
//! background while nobody listens. Each multiplex it receives goes to the
//! station list, to the server map and, with the transmitters heard, to the
//! list of the scanner's page (dxlog.rs).

use super::*;
use rand::seq::SliceRandom;

/// TII results a multiplex waits for: a code is told from the second.
const TII_RESULTS: u32 = 2;
/// A channel whose last LOCAL_SCANS scans all found a multiplex at LOCAL_SNR_DB
/// or more holds a strong local: nothing from afar comes through on it, so a
/// scan in a random order that goes on and on (the background scan too) visits
/// it only every LOCAL_EVERY-th pass (the station list and the server map still
/// get it), and spends the time on the others.
const LOCAL_SCANS: usize = 3;
const LOCAL_SNR_DB: f32 = 20.0;
const LOCAL_EVERY: u64 = 3;
/// The server map takes a scan report a minute: short passes go in one report.
const REPORT_EVERY: Duration = Duration::from_secs(120);
/// The pages get the station list during a scan at once when it has something
/// new, else this often (the times and levels): it is long, and a scan may go
/// on for days.
const LIST_EVERY: Duration = Duration::from_secs(30);

/// How long a scan stays on a channel with a multiplex.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum ScanMode {
    /// As long as its stations and first TII codes take: the scans nobody chose a speed for.
    #[default]
    Auto,
    Fast,
    Normal,
    Precise,
}

impl ScanMode {
    /// The least time on a multiplex.
    fn dwell(self) -> Duration {
        Duration::from_secs(match self {
            ScanMode::Auto => 3,
            ScanMode::Fast => 4,
            ScanMode::Normal => 8,
            ScanMode::Precise => 16,
        })
    }
}

/// The order of the channels.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum ScanOrder {
    /// As in the band, every channel in every pass.
    #[default]
    Band,
    /// A new order each pass (pass_order).
    Random,
}

/// What a scan is to do.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ScanPlan {
    pub mode: ScanMode,
    pub order: ScanOrder,
    /// Times through the channels, 0: until it is stopped.
    pub passes: u32,
    /// The channels chosen; empty: those of the settings.
    pub channels: Vec<String>,
    /// Every reception goes to files too (dxlog.rs ScanLog).
    pub logged: bool,
}

impl ScanPlan {
    /// Once through the band.
    pub fn once() -> ScanPlan {
        ScanPlan { mode: ScanMode::Auto, order: ScanOrder::Band, passes: 1, channels: Vec::new(), logged: false }
    }

    /// As chosen on the scanner's page or by a program (`mode`, `order`,
    /// `passes`, `channels`); what is left out is as in `once`.
    pub fn asked(v: &Value) -> ScanPlan {
        let mut channels: Vec<String> = Vec::new();
        for c in v["channels"].as_array().into_iter().flatten().filter_map(|c| c.as_str()).filter_map(canonical_channel) {
            if !channels.iter().any(|x| x == c) {
                channels.push(c.to_string());
            }
        }
        channels.sort_by_key(|c| channel_order(c));
        ScanPlan {
            mode: serde_json::from_value(v["mode"].clone()).unwrap_or_default(),
            order: serde_json::from_value(v["order"].clone()).unwrap_or_default(),
            passes: v["passes"].as_u64().map_or(1, |n| n.min(u32::MAX as u64) as u32),
            channels,
            logged: true,
        }
    }
}

/// What a scan knows of the channel it is on.
#[derive(Clone, Copy, Debug, Default)]
struct Look {
    /// Since the channel was tuned (at this gain).
    elapsed: Duration,
    signal: bool,
    synced: bool,
    /// The multiplex is known by EId and name.
    named: bool,
    /// Every station has its name, and nothing was added for a while.
    complete: bool,
    /// The station list has it.
    known: bool,
    /// Its data come with errors.
    weak: bool,
    /// Two multiplexes on the channel: what is read is of neither.
    mixed: bool,
    /// TII results that are still to come.
    codes_due: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Verdict {
    Stay,
    /// Nothing at this gain.
    OtherGain,
    /// On to the next channel: the multiplex complete, known by its name, or
    /// as far as it came; or two of them.
    Complete,
    Named,
    TimeUp,
    Mixed,
}

/// Whether a scan stays on its channel. A chosen speed gives a weak signal its
/// whole time to synchronise. The name of a multiplex the list has will do; the
/// stations of a new one are waited for, by a fast scan only for a moment and
/// when it comes in well.
fn verdict(mode: ScanMode, l: &Look, (no_signal, no_sync): (Duration, Duration)) -> Verdict {
    let (secs, dwell) = (Duration::from_secs, mode.dwell());
    let no_sync = if mode == ScanMode::Auto { no_sync } else { no_sync.max(dwell).max(secs(5)) };
    if (!l.signal && l.elapsed > no_signal) || (!l.synced && l.elapsed > no_sync) {
        return Verdict::OtherGain;
    }
    if l.mixed && l.elapsed > dwell.max(secs(7)) {
        return Verdict::Mixed;
    }
    let ready = l.elapsed > dwell && !l.codes_due;
    if ready && l.complete {
        return Verdict::Complete;
    }
    let name_will_do = match mode {
        ScanMode::Auto => false,
        ScanMode::Fast => l.known || l.weak || l.elapsed > secs(7),
        ScanMode::Normal | ScanMode::Precise => l.known,
    };
    if ready && l.named && name_will_do && !l.mixed {
        return Verdict::Named;
    }
    let most = match mode {
        ScanMode::Auto => secs(if l.weak { 25 } else { 12 }),
        ScanMode::Fast => dwell + secs(10),
        ScanMode::Normal | ScanMode::Precise => (dwell + secs(10)).max(secs(if l.weak { 25 } else { 0 })),
    };
    if l.elapsed > most {
        return Verdict::TimeUp;
    }
    Verdict::Stay
}

/// The channels of one pass in a random order: every channel once, in a new
/// order each pass (a scan cut short by a listener does not always leave the
/// top of the band out, and the channel after a strong local is not always the
/// one tuned while the gain recovers), the strong locals left out unless
/// `with_locals` (or unless there is nothing else).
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

/// What a channel gave joins the report of the passes before it: the later
/// reception of a multiplex counts, its codes are those of both.
fn join_report(report: &mut Vec<Value>, new: Value) {
    let Some(old) = report.iter_mut().find(|c| c["channel"] == new["channel"]) else {
        report.push(new);
        return;
    };
    let Some(before) = old["found"].as_array_mut() else { return };
    for mut f in new["found"].as_array().into_iter().flatten().cloned() {
        if let Some(b) = before.iter_mut().find(|b| b["eid"] == f["eid"]) {
            let mut codes: Vec<Value> = f["tii"].as_array().cloned().unwrap_or_default();
            for c in b["tii"].as_array().into_iter().flatten() {
                if !codes.contains(c) {
                    codes.push(c.clone());
                }
            }
            f["tii"] = Value::Array(codes);
            *b = f;
        } else {
            before.push(f);
        }
    }
}

impl Radio {
    /// The channels of the next pass in a random order. `pass`: the passes of
    /// this scan before it (its first one takes every channel); None for the
    /// background scan, one pass each, counted over all of them.
    fn new_pass(&mut self, pool: &[String], pass: Option<u32>) -> Vec<String> {
        let n = pass.map(u64::from).unwrap_or_else(|| {
            self.scan_passes += 1;
            self.scan_passes - 1
        });
        let history = &self.channel_snr;
        pass_order(pool, |c| history.get(c).is_some_and(|h| is_local(h)), n % LOCAL_EVERY == 0, &mut rand::rng())
    }

    /// What a scan found on a channel (the SNR, 0 for nothing).
    fn note_channel_snr(&mut self, channel: String, snr: f32) {
        let h = self.channel_snr.entry(channel).or_default();
        h.push(snr);
        if h.len() > LOCAL_SCANS {
            h.remove(0);
        }
    }

    /// Once through the band, by itself: the first scan of an installation, or
    /// (`silent`) the one in the background.
    pub(super) fn start_scan(&mut self, silent: bool) {
        let order = if silent { ScanOrder::Random } else { ScanOrder::Band };
        self.start_scan_with(silent, ScanPlan { order, ..ScanPlan::once() }, Vec::new());
    }

    /// A scan started by the admin or with the tuning password, and a client
    /// with neither: it may not stop the scan nor tune away from it.
    pub(super) fn scan_guarded(&self, client: u64) -> bool {
        self.scan.as_ref().is_some_and(|s| s.privileged) && !self.hub.may_tune(client)
    }

    /// `only`: the channels a listener may tune to (empty: no limit). False
    /// when no scan was started.
    pub(super) fn start_scan_with(&mut self, silent: bool, plan: ScanPlan, only: Vec<String>) -> bool {
        if self.scan.is_some() || self.fixed_channel.is_some() {
            return false;
        }
        // (a tuner that does not open: the scan would find nothing, and say so)
        if self.device_error.is_some() && !self.device_running && self.eti_input.is_none() && self.dtr100.is_none() {
            log::info!("band scan not started: the input device does not work");
            return false;
        }
        let chosen = !plan.channels.is_empty();
        let mut channels: Vec<String> = if chosen {
            plan.channels.iter().filter(|c| self.settings.has_channel(c)).cloned().collect()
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
        // (a virtual channel is not on the air: a single pass takes those with a
        // stream, as it takes a stream on a channel of the band; one that goes
        // on and on only those chosen)
        if !chosen {
            channels.retain(|c| !is_virtual(c));
            if plan.passes == 1 {
                channels.extend(self.settings.channels().iter().filter(|(n, _)| is_virtual(n)).map(|(n, _)| n.to_string()));
            }
        }
        if matches!(self.settings.device, DeviceConfig::None) {
            let mapped = self.mapped_channels();
            channels = if chosen { mapped.into_iter().filter(|c| channels.contains(c)).collect() } else { mapped };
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
        }
        // a listener scans only the channels they may tune to
        if !only.is_empty() {
            channels.retain(|c| crate::access::channel_allowed(&only, c));
        }
        if channels.is_empty() {
            return false;
        }
        // a random order over the air: a new one each pass, most passes without
        // the strong locals
        let over_air = !matches!(self.settings.device, DeviceConfig::RawFile { .. } | DeviceConfig::None);
        let pool = (plan.order == ScanOrder::Random && over_air).then(|| channels.clone());
        let mut left_out = 0;
        if let Some(p) = &pool {
            channels = self.new_pass(p, (!silent).then_some(0));
            left_out = p.len() - channels.len();
        }
        log::info!(
            "band scan started ({} channels{}{}{})",
            channels.len(),
            if silent { ", background" } else { "" },
            match plan.passes {
                0 => ", on and on".to_string(),
                1 => String::new(),
                n => format!(", {n} times"),
            },
            if left_out > 0 { format!(", strong local channels left for a later pass: {left_out}") } else { String::new() }
        );
        let started = now();
        let return_to = self.channel.clone().map(|c| (c, self.main_service));
        self.scan = Some(BandScan {
            log: plan.logged.then(|| crate::dxlog::ScanLog::new(&self.data_dir, started)),
            plan,
            pass: 0,
            channels,
            index: 0,
            pool,
            phase: ScanPhase::Settle,
            since: Instant::now(),
            found: 0,
            stations: HashSet::new(),
            transmitters: HashSet::new(),
            silent,
            return_to,
            tii: Vec::new(),
            tii_results: 0,
            levels: HashMap::new(),
            snr: f32::NEG_INFINITY,
            other_gain: false,
            gain_ladder: None,
            gain_tried: None,
            seen_signal: false,
            started,
            report: Vec::new(),
            reported: None,
            found_here: Vec::new(),
            list_news: false,
            list_sent: Instant::now(),
            privileged: false,
        });
        self.update_decoding();
        let first = self.scan.as_ref().unwrap().channels[0].clone();
        self.channel = None;
        self.tune(&first);
        true
    }

    /// What the whole passes since the last report gave on each channel, received
    /// on air (in the order of the band, whatever the order of the passes), to
    /// the server map.
    fn send_scan_report(&mut self) {
        let Some(scan) = self.scan.as_mut() else { return };
        let (started, report) = (scan.started, std::mem::take(&mut scan.report));
        scan.started = now();
        scan.reported = Some(Instant::now());
        let mut channels: Vec<Value> = report
            .into_iter()
            .filter(|c| {
                c["channel"]
                    .as_str()
                    .is_some_and(|ch| crate::servermap::source(&self.settings, ch) == "air" && !magicdab_dab::consts::is_cable(ch))
            })
            .collect();
        channels.sort_by_key(|c| c["channel"].as_str().and_then(magicdab_dab::consts::channel_frequency));
        if !channels.is_empty() {
            self.server_map.send_scan(json!({"started": started, "finished": now(), "channels": channels}));
        }
    }

    pub(super) fn stop_scan(&mut self) {
        // (one that goes on and on, stopped: what came since its last report,
        // unless the map would refuse it)
        if self.scan.as_ref().is_some_and(|s| s.pass > 0 && s.reported.is_some_and(|t| t.elapsed() >= REPORT_EVERY / 2)) {
            self.send_scan_report();
        }
        let Some(mut scan) = self.scan.take() else { return };
        // (clips of a scan cut short are not finished)
        self.clips.clear();
        if let Some(l) = scan.log.as_mut() {
            l.write(self.settings.location.as_ref());
            self.dx.save();
        }
        // (cut short: a listener tuned, the scan was stopped; a pass in a random
        // order leaves the strong locals out, which the count alone did not say)
        let left_out = scan.pool.as_ref().map_or(0, |p| p.len().saturating_sub(scan.channels.len()));
        log::info!(
            "band scan {}{}: {} ensemble{}{}",
            if scan.index >= scan.channels.len() {
                "finished".to_string()
            } else {
                format!("stopped after {} of {} channels", scan.index, scan.channels.len())
            },
            if scan.pass > 0 { format!(" of pass {}", scan.pass + 1) } else { String::new() },
            scan.found,
            if scan.found == 1 { "" } else { "s" },
            if left_out > 0 { format!(" (strong local channels not scanned in this pass: {left_out})") } else { String::new() }
        );
        self.service_list.save(&self.data_dir);
        self.hub.broadcast_all(text(&self.service_list_json()));
        // (logos of stations new to the list)
        self.logos_dirty = true;
        self.logos_changed = Some(Instant::now());
        // back where it was; but from an empty channel and with no station
        // chosen (the first scan of a new installation) to the strongest
        // multiplex found, not to silence
        let return_to = scan.return_to.map(|(ch, svc)| {
            let empty = svc.is_none() && !self.service_list.ensembles.iter().any(|e| e.channel == ch);
            let best = self.service_list.ensembles.iter().max_by(|a, b| a.snr.total_cmp(&b.snr)).map(|e| e.channel.clone());
            match best.filter(|_| empty) {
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

    fn scan_look(&self, scan: &BandScan) -> Look {
        let ens = &self.ensemble;
        let elapsed = scan.since.elapsed();
        Look {
            elapsed,
            signal: self.signal.signal,
            synced: self.signal.synced,
            named: ens.eid.is_some() && ens.label.is_some(),
            complete: ens.eid.is_some()
                && ens.label.is_some()
                && !ens.services.is_empty()
                && ens.services.values().all(|s| s.label.is_some())
                && self.ensemble_changed.elapsed() > Duration::from_millis(2500),
            known: self.scan_known(&scan.channels[scan.index]),
            // a synced ensemble with FIC errors gets more time to complete its labels
            weak: self.signal.synced && self.signal.fib_error_rate > 0.01,
            mixed: self.signal_mixed(),
            // (over the air its TII too: the first result comes about 3 s after the
            // tuning, a code is told from the second, 1.5 s later)
            codes_due: scan.tii_results < TII_RESULTS && self.signal.input == "rf" && elapsed < Duration::from_millis(7000),
        }
    }

    /// The station list has the multiplex received, with stations.
    fn scan_known(&self, channel: &str) -> bool {
        self.service_list.ensembles.iter().any(|e| e.channel == channel && Some(e.eid) == self.ensemble.eid && !e.services.is_empty())
    }

    pub(super) fn scan_step(&mut self) {
        let patience = self.scan_patience();
        let Some(scan) = self.scan.as_mut() else { return };
        let elapsed = scan.since.elapsed();
        let mut next = false;
        // nothing at this gain: try the channel at another one before moving on
        let mut other_gain = false;
        scan.seen_signal |= self.signal.signal;
        // (not while the tuning settles: that is the channel before)
        if self.signal.synced && scan.phase != ScanPhase::Settle {
            scan.snr = scan.snr.max(self.signal.snr);
        }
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
            ScanPhase::Wait => {
                let scan = self.scan.as_ref().unwrap();
                let (mode, look) = (scan.plan.mode, self.scan_look(scan));
                let ch = scan.channels[scan.index].clone();
                match verdict(mode, &look, patience) {
                    Verdict::Stay => {}
                    Verdict::OtherGain => other_gain = true,
                    Verdict::Mixed => {
                        log::info!("scan: {ch} a second multiplex on the channel, nothing recorded");
                        next = true;
                    }
                    Verdict::Complete => {
                        if scan.other_gain {
                            if let Some(db) = self.device.status().gain_db {
                                self.gain_seek.learn_db(&ch, db);
                            }
                        }
                        self.scan_found("", true);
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
                    }
                    Verdict::Named => {
                        self.scan_found("", false);
                        next = true;
                    }
                    Verdict::TimeUp => {
                        // keep what could be decoded of a weak ensemble
                        if look.named {
                            self.scan_found("incomplete, ", mode != ScanMode::Fast || look.known);
                        } else if let Some(eid) = self.ensemble.eid {
                            let tii = self.scan.as_ref().map(|s| s.tii.clone()).unwrap_or_default();
                            self.service_list.heard(&ch, eid, self.signal.snr, &tii);
                        }
                        next = true;
                    }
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
            self.scan_next_channel();
        }
    }

    /// The multiplex of the channel, found: in the report for the server map
    /// and in the station list. `join`: with its stations as decoded (`note`:
    /// what the log says of them); otherwise one the list has is only marked as
    /// heard, and another stays out of it.
    fn scan_found(&mut self, note: &str, join: bool) {
        let Some(scan) = self.scan.as_ref() else { return };
        let ch = scan.channels[scan.index].clone();
        let ens = self.ensemble.clone();
        let Some(eid) = ens.eid else { return };
        let label = ens.label.as_ref().map(|l| l.text.trim().to_string()).unwrap_or_default();
        if join {
            let stable = self.dyn_labels.stable(&ens);
            // (counted as found also when the list already had it as it is:
            // update() says whether the list changed, not whether it was heard)
            if self.service_list.update(&ch, self.frequency, &stable, self.signal.snr) {
                log::info!("scan: {ch} {label} ({note}{} services)", ens.services.len());
                self.scan.as_mut().unwrap().list_news = true;
            }
        }
        let scan = self.scan.as_mut().unwrap();
        // (joined to the codes heard before: a pass that caught none keeps them)
        scan.list_news |= self.service_list.heard(&ch, eid, self.signal.snr, &scan.tii);
        scan.found_here.push(json!({
            "eid": format!("{eid:04X}"), "ecc": format!("{:02X}", ens.ecc.unwrap_or(0)), "label": label,
            "snr": (self.signal.snr as f64 * 10.0).round() / 10.0, "tii": scan.tii.clone(), "time": now(),
        }));
        scan.found += 1;
        let ecc = ens.ecc.unwrap_or(0);
        scan.stations.extend(ens.services.values().filter(|s| s.is_audio()).map(|s| (s.ecc.unwrap_or(ecc), s.sid)));
    }

    /// Leaves the channel: what it gave to the lists, then the next one, the
    /// next pass or the end.
    fn scan_next_channel(&mut self) {
        // a weak multiplex left without a complete line-up (no synchronisation
        // for long, at another gain neither): its name and the stations that came
        // through still go into the list
        if self.scan.as_ref().is_some_and(|s| s.found_here.is_empty()) {
            self.scan_keep_partial();
        }
        let receptions = self.scan_receptions();
        for r in receptions {
            if let Some(scan) = self.scan.as_mut() {
                if let (Some(m), Some(s)) = (r.main, r.sub) {
                    scan.transmitters.insert((r.channel.clone(), r.eid, m, s));
                }
                if let Some(l) = scan.log.as_mut() {
                    l.add(&r);
                }
            }
            self.dx.add(r);
        }
        // the pages see the list grow during the scan, not only at its end
        let Some(scan) = self.scan.as_mut() else { return };
        if !scan.found_here.is_empty() && (scan.list_news || scan.list_sent.elapsed() >= LIST_EVERY) {
            (scan.list_news, scan.list_sent) = (false, Instant::now());
            self.hub.broadcast_all(text(&self.service_list_json()));
        }
        let Some(scan) = self.scan.as_ref() else { return };
        // what the scan did not find on the channel missed once more, and what
        // is gone for a day leaves the list
        let ch = scan.channels[scan.index].clone();
        let eids: Vec<u16> =
            scan.found_here.iter().filter_map(|f| f["eid"].as_str().and_then(|e| u16::from_str_radix(e, 16).ok())).collect();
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
        // (what the channel gave: the strong locals are left out of later passes)
        let best = scan.found_here.iter().filter_map(|f| f["snr"].as_f64()).fold(0.0, f64::max) as f32;
        self.note_channel_snr(ch, best);
        let scan = self.scan.as_mut().unwrap();
        let found = std::mem::take(&mut scan.found_here);
        join_report(&mut scan.report, json!({"channel": scan.channels[scan.index], "found": found}));
        scan.index += 1;
        scan.other_gain = false;
        scan.gain_ladder = None;
        scan.gain_tried = None;
        scan.seen_signal = false;
        scan.tii.clear();
        scan.tii_results = 0;
        scan.levels.clear();
        scan.snr = f32::NEG_INFINITY;
        if scan.index >= scan.channels.len() && !self.scan_next_pass() {
            self.stop_scan();
            return;
        }
        let scan = self.scan.as_mut().unwrap();
        scan.phase = ScanPhase::Settle;
        scan.since = Instant::now();
        let ch = scan.channels[scan.index].clone();
        self.tune(&ch);
        self.broadcast_state();
    }

    /// A pass is done: its report and files, and the next one begins. False after the last.
    fn scan_next_pass(&mut self) -> bool {
        let Some(scan) = self.scan.as_mut() else { return false };
        let again = scan.plan.passes == 0 || scan.pass + 1 < scan.plan.passes;
        if !again || scan.reported.is_none_or(|t| t.elapsed() >= REPORT_EVERY) {
            self.send_scan_report();
        }
        let Some(scan) = self.scan.as_mut() else { return false };
        if let Some(l) = scan.log.as_mut() {
            l.write(self.settings.location.as_ref());
        }
        if !again {
            return false;
        }
        log::info!("scan: pass {} done, {} ensembles", scan.pass + 1, scan.found);
        scan.pass += 1;
        scan.index = 0;
        scan.found = 0;
        scan.stations.clear();
        scan.transmitters.clear();
        if let Some(p) = scan.pool.clone() {
            let pass = scan.pass;
            let order = self.new_pass(&p, Some(pass));
            self.scan.as_mut().unwrap().channels = order;
        }
        self.service_list.save(&self.data_dir);
        true
    }

    /// The multiplex of the channel being left, when its name and at least one
    /// station came through: into the list as an incomplete one, counted as
    /// found (by a fast scan only one the list has).
    fn scan_keep_partial(&mut self) {
        let Some(scan) = self.scan.as_ref() else { return };
        let ens = &self.ensemble;
        let named = ens.eid.is_some() && ens.label.is_some();
        if self.signal_mixed() || !named || !ens.services.values().any(|s| s.is_audio() && s.label.is_some()) {
            return;
        }
        let join = scan.plan.mode != ScanMode::Fast || self.scan_known(&scan.channels[scan.index]);
        self.scan_found("weak, ", join);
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

#[cfg(test)]
mod step_tests {
    use super::*;

    const PATIENCE: (Duration, Duration) = (Duration::from_millis(1500), Duration::from_millis(4000));

    /// A multiplex new to the list, received well, `s` seconds after the tuning.
    fn at(s: f32) -> Look {
        Look { elapsed: Duration::from_secs_f32(s), signal: true, synced: true, named: s > 1.0, codes_due: s < 4.5, ..Look::default() }
    }

    /// When a scan leaves a channel that looks like `f` says, and how.
    fn left(mode: ScanMode, f: impl Fn(f32) -> Look) -> (f32, Verdict) {
        (1..600)
            .map(|i| i as f32 / 10.0)
            .find_map(|s| Some((s, verdict(mode, &f(s), PATIENCE))).filter(|(_, v)| *v != Verdict::Stay))
            .unwrap()
    }

    #[test]
    fn a_complete_multiplex_is_left_as_soon_as_the_speed_allows() {
        let complete = |s| Look { complete: s > 2.5, ..at(s) };
        assert_eq!(left(ScanMode::Auto, complete), (4.5, Verdict::Complete));
        assert_eq!(left(ScanMode::Fast, complete), (4.5, Verdict::Complete));
        assert_eq!(left(ScanMode::Normal, complete), (8.1, Verdict::Complete));
        assert_eq!(left(ScanMode::Precise, complete), (16.1, Verdict::Complete));
    }

    #[test]
    fn the_name_will_do_for_a_fast_scan_and_for_a_multiplex_the_list_has() {
        let known = |s| Look { known: true, ..at(s) };
        assert_eq!(left(ScanMode::Fast, known), (4.5, Verdict::Named));
        assert_eq!(left(ScanMode::Fast, |s| Look { weak: true, ..at(s) }), (4.5, Verdict::Named));
        // (a new one that comes in well: a moment for its stations, once)
        assert_eq!(left(ScanMode::Fast, at), (7.1, Verdict::Named));
        assert_eq!(left(ScanMode::Fast, |s| Look { complete: s > 5.5, ..at(s) }), (5.6, Verdict::Complete));
        assert_eq!(left(ScanMode::Normal, known), (8.1, Verdict::Named));
        assert_eq!(left(ScanMode::Precise, known), (16.1, Verdict::Named));
        // (a new one gets time for its stations, a weak one more of it)
        assert_eq!(left(ScanMode::Normal, at), (18.1, Verdict::TimeUp));
        assert_eq!(left(ScanMode::Precise, at), (26.1, Verdict::TimeUp));
        assert_eq!(left(ScanMode::Normal, |s| Look { weak: true, ..at(s) }), (25.1, Verdict::TimeUp));
        // (no speed chosen: the stations of a known one are waited for too)
        assert_eq!(left(ScanMode::Auto, known), (12.1, Verdict::TimeUp));
        assert_eq!(left(ScanMode::Auto, |s| Look { weak: true, ..at(s) }), (25.1, Verdict::TimeUp));
        assert_eq!(left(ScanMode::Fast, |s| Look { named: false, ..at(s) }), (14.1, Verdict::TimeUp));
    }

    #[test]
    fn without_a_signal_another_gain_is_tried() {
        let nothing = |s| Look { signal: false, synced: false, ..at(s) };
        for mode in [ScanMode::Auto, ScanMode::Fast, ScanMode::Normal, ScanMode::Precise] {
            assert_eq!(left(mode, nothing), (1.6, Verdict::OtherGain));
        }
        // a chosen speed gives a weak one its whole time to synchronise
        let no_sync = |s| Look { synced: false, named: false, ..at(s) };
        assert_eq!(left(ScanMode::Auto, no_sync), (4.1, Verdict::OtherGain));
        assert_eq!(left(ScanMode::Fast, no_sync), (5.1, Verdict::OtherGain));
        assert_eq!(left(ScanMode::Normal, no_sync), (8.1, Verdict::OtherGain));
        assert_eq!(left(ScanMode::Precise, no_sync), (16.1, Verdict::OtherGain));
    }

    #[test]
    fn two_multiplexes_on_a_channel_are_not_taken_for_one() {
        let mixed = |s| Look { mixed: true, known: true, ..at(s) };
        assert_eq!(left(ScanMode::Auto, mixed), (7.1, Verdict::Mixed));
        assert_eq!(left(ScanMode::Fast, mixed), (7.1, Verdict::Mixed));
        assert_eq!(left(ScanMode::Precise, mixed), (16.1, Verdict::Mixed));
    }

    #[test]
    fn a_scan_does_what_the_page_asks_for() {
        assert_eq!(ScanPlan::asked(&json!({"action": "start"})), ScanPlan { logged: true, ..ScanPlan::once() });
        let p =
            ScanPlan::asked(&json!({"mode": "fast", "order": "random", "passes": 0, "channels": ["12D", "5a", "99Z", "12D", 7, "11B"]}));
        assert_eq!((p.mode, p.order, p.passes), (ScanMode::Fast, ScanOrder::Random, 0));
        assert_eq!(p.channels, ["5A", "11B", "12D"]);
        let p = ScanPlan::asked(&json!({"mode": "warp", "order": 3, "passes": -1, "channels": "5A"}));
        assert_eq!(p, ScanPlan { logged: true, ..ScanPlan::once() });
    }

    #[test]
    fn short_passes_go_in_one_report() {
        let found = |eid: &str, snr: f64, tii: &[&str]| json!({"eid": eid, "snr": snr, "tii": tii});
        let mut r = Vec::new();
        join_report(&mut r, json!({"channel": "5A", "found": []}));
        join_report(&mut r, json!({"channel": "11B", "found": [found("1F35", 8.0, &["7-1", "7-2"])]}));
        join_report(&mut r, json!({"channel": "5A", "found": [found("1F36", 3.0, &[])]}));
        join_report(&mut r, json!({"channel": "11B", "found": [found("1F35", 9.5, &["7-3", "7-1"]), found("1F37", 1.0, &["2-1"])]}));
        // (a pass without it does not take it out)
        join_report(&mut r, json!({"channel": "11B", "found": []}));
        assert_eq!(
            Value::Array(r),
            json!([
                {"channel": "5A", "found": [found("1F36", 3.0, &[])]},
                {"channel": "11B", "found": [found("1F35", 9.5, &["7-3", "7-1", "7-2"]), found("1F37", 1.0, &["2-1"])]},
            ])
        );
    }
}
