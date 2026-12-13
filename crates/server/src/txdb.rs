//! Transmitter database for TII decoding, imported from a CSV file.
//!
//! The format: columns separated by semicolons (id; country; channel; label; EId; TII; location;
//! latitude; longitude; altitude; height; polarization; frequency MHz; power kW).

use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Transmitter {
    pub country: String,
    pub channel: String,
    pub label: String,
    pub eid: u16,
    pub ecc: u8,
    pub main: u8,
    pub sub: u8,
    pub location: String,
    pub lat: f64,
    pub lon: f64,
    pub altitude: f64,
    pub height: f64,
    pub polarization: String,
    pub frequency: u32,
    pub power_kw: f32,
}

/// A code found only on another channel names a transmitter at most this far
/// from the receiver (`TxDb::find`).
const MOVED_KM: f64 = 300.0;

#[derive(Default)]
pub struct TxDb {
    by_key: HashMap<(u16, u8, u8), Vec<Transmitter>>,
    pub count: usize,
    pub updated: Option<i64>,
}

/// ECC per ISO country code.
fn ecc_for_country(c: &str) -> u8 {
    match c {
        "AT" | "BE" | "DE" | "IT" | "MT" | "AL" | "HU" | "RU" | "AD" | "IL" | "DZ" | "EG" => 0xE0,
        "CH" | "DK" | "FR" | "GB" | "GI" | "GR" | "LU" | "FI" | "BG" | "RO" | "CY" | "SM" => 0xE1,
        "CZ" | "ES" | "MC" | "NO" | "PL" | "RS" | "SK" | "TN" | "VA" | "LT" | "IS" | "LI" | "MA" => 0xE2,
        "AZ" | "HR" | "IE" | "NL" | "SE" | "TR" | "ME" | "LV" | "BY" | "KZ" => 0xE3,
        "MK" | "SI" | "TM" | "UA" | "PT" | "EE" | "MD" | "BA" | "GE" | "AM" | "XK" => 0xE4,
        "AU" | "MY" => 0xF0,
        "IR" | "KR" | "OM" => 0xF1,
        "ID" | "KW" | "QA" => 0xF2,
        "TH" => 0xF3,
        "ZA" => 0xD0,
        _ => 0,
    }
}

impl TxDb {
    pub fn file(dir: &Path) -> PathBuf {
        dir.join("transmitters.csv")
    }

    /// Save a transmitter CSV by replacing the old file atomically.
    pub fn save_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
        let tmp = path.with_extension("csv.tmp");
        let result = std::fs::write(&tmp, contents).and_then(|_| std::fs::rename(&tmp, path));

        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }

        result
    }

    pub fn load(dir: &Path) -> Self {
        let path = Self::file(dir);
        let mut db = TxDb::default();
        if let Ok(txt) = std::fs::read_to_string(&path) {
            db.parse(&txt);
            db.updated = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
        }
        db
    }

    /// Parse CSV content; returns the number of transmitters.
    pub fn parse(&mut self, txt: &str) -> usize {
        self.by_key.clear();
        self.count = 0;
        let txt = txt.trim_start_matches('\u{feff}');
        for (n, line) in txt.lines().enumerate() {
            if n == 0 && !line.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
                // header line
                continue;
            }
            let cols: Vec<&str> = line.split(';').map(|c| c.trim()).collect();
            if cols.len() < 14 || cols[5].is_empty() {
                continue;
            }
            let lat: f64 = cols[7].replace(',', ".").parse().unwrap_or(f64::NAN);
            let lon: f64 = cols[8].replace(',', ".").parse().unwrap_or(f64::NAN);
            if !lat.is_finite() || !lon.is_finite() || lat.abs() > 90.0 || lon.abs() > 180.0 {
                continue;
            }
            let Ok(eid) = u16::from_str_radix(cols[4].trim_start_matches("0x"), 16) else { continue };
            let Ok(tii) = cols[5].parse::<u16>() else { continue };
            let country = cols[1].to_uppercase();
            let tx = Transmitter {
                ecc: ecc_for_country(&country),
                country,
                channel: cols[2].to_string(),
                label: cols[3].to_string(),
                eid,
                main: (tii / 100) as u8,
                sub: (tii % 100) as u8,
                location: cols[6].to_string(),
                lat,
                lon,
                altitude: cols[9].replace(',', ".").parse().unwrap_or(0.0),
                height: cols[10].replace(',', ".").parse().unwrap_or(0.0),
                polarization: cols[11].to_string(),
                frequency: (cols[12].replace(',', ".").parse::<f64>().unwrap_or(0.0) * 1000.0).round() as u32,
                power_kw: cols[13].replace(',', ".").parse().unwrap_or(0.0),
            };
            self.by_key.entry((tx.eid, tx.main, tx.sub)).or_default().push(tx);
            self.count += 1;
        }
        self.count
    }

    /// Look up a transmitter by ensemble id, ECC, TII code and frequency (kHz);
    /// of several with all that alike, the nearest to `near` (lat, lon): a
    /// network reuses its codes in another region, on the same frequency.
    /// A code the list has only on another channel: a multiplex that moved (the
    /// list behind), so only a transmitter within `MOVED_KM` of the receiver, as
    /// the server map does (dab-dx-aggregator txdb.js). Far away it is a misread
    /// code (two transmitters mixed, the distorted TII of a strong one), not
    /// that transmitter: one 572 km off on the other channel got the place before.
    pub fn find(&self, eid: u16, ecc: Option<u8>, main: u8, sub: u8, freq_khz: u32, near: Option<(f64, f64)>) -> Option<&Transmitter> {
        let list = self.by_key.get(&(eid, main, sub))?;
        let dist = |t: &Transmitter| near.map(|(lat, lon)| distance_azimuth(lat, lon, t.lat, t.lon).0);
        // (a few kHz either way: lists give MHz with three decimals)
        let on = |t: &&Transmitter| freq_khz == 0 || t.frequency == 0 || t.frequency.abs_diff(freq_khz) <= 8;
        let key = |t: &&Transmitter| {
            let ecc_penalty = match ecc {
                Some(e) if t.ecc != 0 && t.ecc != e => 1_000_000i64,
                _ => 0,
            };
            (ecc_penalty, dist(t).map_or(0, |d| (d * 1000.0) as i64))
        };
        // prefer a matching ECC, then the nearest
        if let Some(t) = list.iter().filter(on).min_by_key(key) {
            return Some(t);
        }
        near?;
        list.iter().filter(|t| dist(t).is_some_and(|d| d <= MOVED_KM)).min_by_key(key)
    }

    /// The transmitters within `km` of `lat`, `lon`.
    pub fn within(&self, lat: f64, lon: f64, km: f64) -> Vec<&Transmitter> {
        self.by_key.values().flatten().filter(|t| distance_azimuth(lat, lon, t.lat, t.lon).0 <= km).collect()
    }

    /// All transmitters of an ensemble (for showing undetected ones on the map).
    pub fn ensemble(&self, eid: u16) -> Vec<&Transmitter> {
        self.by_key.iter().filter(|((e, _, _), _)| *e == eid).flat_map(|(_, v)| v.iter()).collect()
    }

    /// How far (km) from `lat`, `lon` the ensemble on `freq_khz` comes: its
    /// nearest transmitter heard (`heard`: TII codes), else its nearest one
    /// known on that frequency (every one is at least that far); with the
    /// code of the transmitter heard.
    pub fn reception_km(
        &self,
        eid: u16,
        ecc: Option<u8>,
        freq_khz: u32,
        heard: &[(u8, u8)],
        lat: f64,
        lon: f64,
    ) -> Option<(f64, Option<(u8, u8)>)> {
        let km = |t: &Transmitter| distance_azimuth(lat, lon, t.lat, t.lon).0;
        let nearest = |a: &(f64, Option<(u8, u8)>), b: &(f64, Option<(u8, u8)>)| a.0.total_cmp(&b.0);
        let tx = heard
            .iter()
            .filter_map(|&(m, s)| self.find(eid, ecc, m, s, freq_khz, Some((lat, lon))).map(|t| (km(t), Some((m, s)))))
            .min_by(nearest);
        tx.or_else(|| {
            self.ensemble(eid)
                .into_iter()
                .filter(|t| t.frequency.abs_diff(freq_khz) <= 50 && ecc.is_none_or(|e| t.ecc == 0 || t.ecc == e))
                .map(|t| (km(t), None))
                .min_by(nearest)
        })
    }
}

/// Great circle distance (km) and initial bearing (degrees) between two points.
pub fn distance_azimuth(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> (f64, f64) {
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dl = (lon2 - lon1).to_radians();
    let dp = p2 - p1;
    let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    let d = 2.0 * 6371.0 * a.sqrt().atan2((1.0 - a).sqrt());
    let y = dl.sin() * p2.cos();
    let x = p1.cos() * p2.sin() - p1.sin() * p2.cos() * dl.cos();
    let az = (y.atan2(x).to_degrees() + 360.0) % 360.0;
    (d, az)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir() -> PathBuf {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("magicdab-txdb-test-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn atomic_save_replaces_the_existing_csv() {
        let dir = test_dir();
        let path = dir.join("transmitters.csv");

        std::fs::write(&path, "old database").unwrap();
        TxDb::save_atomic(&path, "new database").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new database");
        assert!(!path.with_extension("csv.tmp").exists());

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_atomic_save_keeps_the_existing_csv() {
        let dir = test_dir();
        let path = dir.join("transmitters.csv");
        let tmp = path.with_extension("csv.tmp");

        std::fs::write(&path, "old database").unwrap();

        // A directory at the temporary-file path forces the write to fail.
        std::fs::create_dir(&tmp).unwrap();

        assert!(TxDb::save_atomic(&path, "new database").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old database");

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn csv_without_numeric_tii_entries_is_rejected() {
        let mut db = TxDb::default();

        let csv = "id;country;channel;label;eid;tii;location;lat;lon;alt;height;pol;freq;power\n\
                   1;CH;10A;Test;4405;none;Test location;47.4;7.7;0;0;V;209.936;1\n";

        assert_eq!(db.parse(csv), 0);
        assert_eq!(db.count, 0);
    }

    #[test]
    fn a_multiplex_is_as_far_as_its_nearest_transmitter_heard_else_known() {
        let mut db = TxDb::default();
        db.parse(
            "id;country;channel;label;eid;tii;location;lat;lon;alt;height;pol;freq;power\n\
             1;PL;10D;MUX;3A01;101;Near;50.0;19.0;0;0;H;215.072;10\n\
             2;PL;10D;MUX;3A01;102;Far;52.5;19.0;0;0;H;215.072;10\n\
             3;PL;5A;MUX;3A01;103;Other channel;50.1;19.0;0;0;H;174.928;10\n",
        );
        let at = |heard: &[(u8, u8)], f: u32| db.reception_km(0x3A01, Some(0xE2), f, heard, 50.0, 19.0).map(|(d, c)| (d.round(), c));
        // the far one heard alone, both heard, none heard (the nearest known on 10D)
        assert_eq!(at(&[(1, 2)], 215072), Some((278.0, Some((1, 2)))));
        assert_eq!(at(&[(1, 2), (1, 1)], 215072), Some((0.0, Some((1, 1)))));
        assert_eq!(at(&[], 215072), Some((0.0, None)));
        assert_eq!(at(&[], 174928).map(|x| x.0), Some(11.0));
        assert_eq!(at(&[], 227360), None);
    }

    /// One code on one frequency in two regions (a national network): the
    /// transmitter near the receiver, not the first in the list.
    #[test]
    fn of_two_transmitters_with_one_code_the_nearer_one() {
        let mut db = TxDb::default();
        db.parse(
            "id;country;channel;label;eid;tii;location;lat;lon;alt;height;pol;freq;power\n\
             1;PL;8B;MUX;3A02;1002;Far away;49.2;19.6;0;0;V;197.648;5\n\
             2;PL;8B;MUX;3A02;1002;Here;50.0;19.0;0;0;V;197.648;5\n",
        );
        let find = |near| db.find(0x3A02, Some(0xE2), 10, 2, 197648, near).map(|t| t.location.clone());
        assert_eq!(find(Some((50.01, 19.0))).as_deref(), Some("Here"));
        assert_eq!(find(Some((49.25, 19.6))).as_deref(), Some("Far away"));
        // (no position of the receiver: one of them)
        assert!(find(None).is_some());
    }

    /// A code the list has only on another channel gets no transmitter (a
    /// misread code got a place 500 km away on another channel before).
    #[test]
    fn a_code_only_on_another_channel_is_no_transmitter() {
        let mut db = TxDb::default();
        db.parse(
            "id;country;channel;label;eid;tii;location;lat;lon;alt;height;pol;freq;power\n\
             1;PL;8A;MUX;3A02;1808;Other channel;49.2;19.6;0;0;V;195.936;5\n\
             2;PL;8B;MUX;3A02;0908;Here;50.0;19.0;0;0;V;197.648;5\n",
        );
        // (no position of the receiver: nothing on another channel)
        assert!(db.find(0x3A02, Some(0xE2), 18, 8, 197648, None).is_none());
        assert_eq!(db.find(0x3A02, Some(0xE2), 9, 8, 197648, None).map(|t| t.location.as_str()), Some("Here"));
        // far away on another channel: a misread code; nearby: a multiplex that moved
        assert!(db.find(0x3A02, Some(0xE2), 18, 8, 197648, Some((54.5, 18.6))).is_none());
        assert!(db.find(0x3A02, Some(0xE2), 18, 8, 197648, Some((50.0, 19.0))).is_some());
        // (the frequency not known, e.g. an ETI stream: as before)
        assert!(db.find(0x3A02, Some(0xE2), 18, 8, 0, None).is_some());
    }
}
