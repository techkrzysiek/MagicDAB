//! The transmitters heard, for the list of the scanner's page (dxlog.rs): by the
//! scans, while somebody listens, and at first those of the station list.

use super::scan::ScanMode;
use super::*;
use crate::dxlog::Reception;

/// While a channel stays tuned, the last reception of its transmitters is
/// brought up to date this often.
const AGAIN: Duration = Duration::from_secs(60);

fn country(ecc: u8, eid: u16) -> Option<String> {
    magicdab_dab::tables::country(ecc, (eid >> 12) as u8).map(|c| c.0.to_string())
}

/// Whether a transmitter the lists have under another EId (`listed`: the name of
/// its multiplex there) is another multiplex's than the one received (`name`).
/// With the same name, and no such multiplex heard here (`here`), it is this
/// one's: it has a new EId and the lists are behind.
fn of_another(name: &str, listed: &str, here: bool) -> bool {
    here || !name.trim().eq_ignore_ascii_case(listed.trim())
}

impl Radio {
    /// The multiplex received on `channel`, as a reception without a code. None
    /// without its name and for what does not come over the air.
    fn multiplex_heard(&self, channel: &str, snr: f32) -> Option<Reception> {
        let from = crate::servermap::source(&self.settings, channel);
        if from != "air" && !(from == "file" && matches!(self.settings.device, DeviceConfig::RawFile { .. })) {
            return None;
        }
        let ens = &self.ensemble;
        let (eid, label, ecc) = (ens.eid?, ens.label.as_ref()?, ens.ecc.unwrap_or(0));
        Some(Reception {
            time: now(),
            channel: channel.to_string(),
            frequency: self.frequency,
            ueid: format!("{ecc:02X}{eid:04X}"),
            eid,
            label: label.text.clone(),
            services: ens.services.values().filter(|s| s.is_audio()).count(),
            snr: if snr.is_finite() { r1(snr) } else { 0.0 },
            country: country(ecc, eid),
            ..Reception::default()
        })
    }

    /// The transmitter of a code heard with the multiplex `m`, where the lists
    /// have it. `others`: the multiplexes heard on the channel here (`eids_on_channel`):
    /// a transmitter of one of them is that one's reception.
    fn transmitter_heard(&self, m: &Reception, others: &[u16], main: u8, sub: u8, level: Option<f32>) -> Reception {
        let mut r = Reception { main: Some(main), sub: Some(sub), level: level.map(r1), ..m.clone() };
        let near = self.settings.location.as_ref().map(|l| (l.lat, l.lon));
        let ecc = u8::from_str_radix(&m.ueid[..2], 16).ok().filter(|e| *e != 0);
        let Some(t) = self.txdb.find_on_channel(m.eid, others, ecc, main, sub, m.frequency, near) else { return r };
        let own = self.service_list.ensembles.iter().find(|e| e.channel == m.channel && e.eid == t.eid);
        if t.eid != m.eid && of_another(&m.label, &t.label, own.is_some()) {
            let ecc = own.map(|e| e.ecc).filter(|e| *e != 0).unwrap_or(t.ecc);
            r.eid = t.eid;
            r.ueid = format!("{ecc:02X}{:04X}", t.eid);
            r.label = own.map_or_else(|| t.label.clone(), |e| e.label.clone());
            r.services = own.map_or(0, |e| e.services.len());
            r.country = country(ecc, t.eid);
        }
        r.location = Some(t.location.clone());
        (r.lat, r.lon) = (Some(t.lat), Some(t.lon));
        (r.altitude, r.height, r.power) = (Some(t.altitude), Some(t.height), Some(t.power_kw));
        if let Some(l) = &self.settings.public_location() {
            let (d, a) = distance_azimuth(l.lat, l.lon, t.lat, t.lon);
            (r.distance, r.azimuth) = (Some((d * 10.0).round() / 10.0), Some((a * 10.0).round() / 10.0));
        }
        r
    }

    /// The transmitters of the channel a scan leaves, by their TII codes; the
    /// multiplex alone when none came. None of two multiplexes mixed, unless a
    /// speed was chosen (somebody looks at what comes through then).
    pub(super) fn scan_receptions(&self) -> Vec<Reception> {
        let Some(scan) = self.scan.as_ref() else { return Vec::new() };
        if self.signal_mixed() && scan.plan.mode == ScanMode::Auto {
            return Vec::new();
        }
        let channel = &scan.channels[scan.index];
        let Some(m) = self.multiplex_heard(channel, scan.snr) else { return Vec::new() };
        if scan.levels.is_empty() {
            return vec![m];
        }
        let others = self.eids_on_channel(channel);
        let mut codes: Vec<(&(u8, u8), &f32)> = scan.levels.iter().collect();
        codes.sort_by(|a, b| b.1.total_cmp(a.1));
        codes.into_iter().map(|(&(main, sub), &level)| self.transmitter_heard(&m, &others, main, sub, Some(level))).collect()
    }

    /// The transmitters of the channel tuned without a scan: each counts once
    /// per tuning, its last reception goes on with the time.
    pub(super) fn note_transmitters(&mut self) {
        let new = self.tii_codes.iter().any(|c| !self.dx_noted.contains(&(c.main, c.sub)));
        if self.tii_codes.is_empty() || !(new || self.dx_noted_at.elapsed() >= AGAIN) || self.signal_mixed() {
            return;
        }
        let Some(channel) = self.channel.clone() else { return };
        let Some(m) = self.multiplex_heard(&channel, self.signal.snr) else { return };
        let others = self.eids_on_channel(&channel);
        for c in self.tii_codes.clone() {
            let r = self.transmitter_heard(&m, &others, c.main, c.sub, Some(c.level_db));
            if self.dx_noted.insert((c.main, c.sub)) {
                self.dx.add(r);
            } else {
                self.dx.go_on(r);
            }
        }
        self.dx_noted_at = Instant::now();
    }

    /// The first start with this list: the transmitters the station list knows
    /// by their codes, from scans and listening before.
    pub(super) fn seed_transmitters(&mut self) {
        let mut found = Vec::new();
        for e in self.service_list.ensembles.iter().filter(|e| crate::servermap::source(&self.settings, &e.channel) == "air") {
            let others = self.eids_on_channel(&e.channel);
            let m = Reception {
                time: e.last_seen,
                channel: e.channel.clone(),
                frequency: e.frequency,
                ueid: format!("{:02X}{:04X}", e.ecc, e.eid),
                eid: e.eid,
                label: e.label.clone(),
                services: e.services.len(),
                snr: r1(e.snr),
                country: country(e.ecc, e.eid),
                ..Reception::default()
            };
            for code in &e.tii {
                let Some((Ok(main), Ok(sub))) = code.split_once('-').map(|(m, s)| (m.parse(), s.parse())) else { continue };
                let time = e.tii_heard.get(code).copied().unwrap_or(e.last_seen);
                found.push(Reception { time, ..self.transmitter_heard(&m, &others, main, sub, None) });
            }
        }
        if !found.is_empty() {
            log::info!("scanner: {} transmitters taken from the station list", found.len());
        }
        for r in found {
            self.dx.add(r);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_eid_does_not_make_another_multiplex() {
        assert!(!of_another("Example Mux", "EXAMPLE MUX ", false));
        assert!(of_another("Example Mux", "Other Mux", false));
        // (two of one name on a channel, both heard: neighbouring regions of a network)
        assert!(of_another("Example Mux", "Example Mux", true));
    }
}
