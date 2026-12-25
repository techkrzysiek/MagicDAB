//! What was heard, a row per transmitter: radio/heard.rs adds the receptions, the
//! scanner's page shows the rows. Kept in `data/scanner/dx-results.json` until
//! somebody clears it. A scan started on that page also has every reception of
//! it in files (`ScanLog`).

use crate::config::Location;
use crate::servicelist::now;
use crate::view;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Rows kept: the transmitters heard longest ago leave first.
const ROWS: usize = 2000;
/// Receptions a scan keeps for its JSON file: the latest.
const RECEPTIONS: usize = 5000;
const FILE: &str = "dx-results.json";
/// How often the files of a running scan are written.
const WRITE_EVERY: Duration = Duration::from_secs(30);

/// A transmitter heard on a channel by its TII code, or a multiplex heard
/// without one (`main` and `sub` are None).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reception {
    pub time: i64,
    pub channel: String,
    pub frequency: u32,
    /// ECC and EId in hex; the ECC is 00 as long as it did not come.
    pub ueid: String,
    pub eid: u16,
    pub label: String,
    pub services: usize,
    pub snr: f64,
    pub main: Option<u8>,
    pub sub: Option<u8>,
    pub level: Option<f64>,
    pub location: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    /// The transmitter's site above sea level and its antenna above the ground, m.
    pub altitude: Option<f64>,
    pub height: Option<f64>,
    pub power: Option<f32>,
    pub distance: Option<f64>,
    pub azimuth: Option<f64>,
    pub country: Option<String>,
}

impl Reception {
    fn no_ecc(&self) -> bool {
        self.ueid.starts_with("00")
    }

    /// The same transmitter (an ECC not received yet fits any).
    fn same(&self, o: &Reception) -> bool {
        self.eid == o.eid
            && (self.main, self.sub) == (o.main, o.sub)
            && self.channel == o.channel
            && (self.ueid == o.ueid || self.no_ecc() || o.no_ecc())
    }
}

/// A transmitter's last reception, and all of them in short.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    /// Its number for the pages, new at every start of the program.
    #[serde(default)]
    id: u32,
    #[serde(flatten)]
    last: Reception,
    #[serde(default)]
    first: i64,
    #[serde(default)]
    count: u32,
    /// The best SNR it came with.
    #[serde(default)]
    best: f64,
}

impl Row {
    fn new(r: Reception) -> Row {
        Row { id: 0, first: r.time, count: 1, best: r.snr, last: r }
    }

    /// Another row of the same transmitter joins this one.
    fn join(&mut self, o: Row) {
        self.first = self.first.min(o.first);
        self.count = self.count.saturating_add(o.count);
        self.best = self.best.max(o.best);
        let old = if o.last.time >= self.last.time { std::mem::replace(&mut self.last, o.last) } else { o.last };
        let new = &mut self.last;
        // (what the later reception did not bring stays as it was known)
        if new.no_ecc() && !old.no_ecc() {
            (new.ueid, new.country) = (old.ueid, old.country);
        }
        if new.label.trim().is_empty() {
            new.label = old.label;
        }
        if new.location.is_none() {
            (new.location, new.lat, new.lon) = (old.location, old.lat, old.lon);
            (new.altitude, new.height, new.power) = (old.altitude, old.height, old.power);
            (new.distance, new.azimuth) = (old.distance, old.azimuth);
        }
    }
}

/// The list of the scanner's page.
pub struct DxLog {
    file: PathBuf,
    rows: Vec<Row>,
    next_id: u32,
    /// Rows the pages do not have as they are now (their ids), and whether
    /// rows left, so that they need the whole list.
    news: Vec<u32>,
    whole: bool,
    unsaved: bool,
    saved: Instant,
    first_time: bool,
}

impl DxLog {
    /// The list as it was saved, empty without one. One with a row per
    /// reception (as older versions kept it) gets a row per transmitter.
    pub fn load(data_dir: &Path) -> DxLog {
        let file = data_dir.join("scanner").join(FILE);
        let saved: Option<Vec<Row>> = std::fs::read(&file).ok().and_then(|d| serde_json::from_slice(&d).ok());
        let first_time = saved.as_ref().is_none_or(|s| s.iter().any(|r| r.count == 0));
        let saved = saved.unwrap_or_default();
        let mut log =
            DxLog { file, rows: Vec::new(), next_id: 1, news: Vec::new(), whole: false, unsaved: false, saved: Instant::now(), first_time };
        for r in saved {
            log.join(if r.count == 0 { Row::new(r.last) } else { r });
        }
        log.trim();
        (log.news, log.whole) = (Vec::new(), false);
        log
    }

    fn join(&mut self, new: Row) {
        let id = match self.rows.iter_mut().find(|r| r.last.same(&new.last)) {
            Some(r) => {
                r.join(new);
                r.id
            }
            None => {
                let id = self.next_id;
                self.next_id += 1;
                self.rows.push(Row { id, ..new });
                id
            }
        };
        if !self.news.contains(&id) {
            self.news.push(id);
        }
    }

    fn trim(&mut self) {
        if self.rows.len() > ROWS {
            self.rows.sort_by_key(|r| std::cmp::Reverse(r.last.time));
            self.rows.truncate(ROWS);
            self.whole = true;
        }
    }

    /// No such list was kept before (or one with a row per reception).
    pub fn first_time(&self) -> bool {
        self.first_time
    }

    pub fn add(&mut self, r: Reception) {
        self.join(Row::new(r));
        self.trim();
        self.unsaved = true;
    }

    /// The last reception of a transmitter goes on: a later time and what else
    /// it brings, not another reception.
    pub fn go_on(&mut self, r: Reception) {
        if self.rows.iter().any(|x| x.last.same(&r)) {
            self.join(Row { count: 0, ..Row::new(r) });
            self.unsaved = true;
        } else {
            self.add(r);
        }
    }

    pub fn clear(&mut self) {
        self.rows.clear();
        self.whole = true;
        self.unsaved = true;
    }

    /// The whole list, for a page that opens the scanner.
    pub fn json(&self) -> Value {
        json!({"type": "dxResults", "results": self.rows})
    }

    /// What changed since the last call: the rows, or the whole list when some left it.
    pub fn news(&mut self) -> Option<Value> {
        let ids = std::mem::take(&mut self.news);
        if std::mem::take(&mut self.whole) {
            return Some(self.json());
        }
        let rows: Vec<&Row> = self.rows.iter().filter(|r| ids.contains(&r.id)).collect();
        (!rows.is_empty()).then(|| json!({"type": "dxRows", "rows": rows}))
    }

    pub fn save_if_due(&mut self, every: Duration) {
        if self.unsaved && self.saved.elapsed() > every {
            self.save();
        }
    }

    pub fn save(&mut self) {
        self.saved = Instant::now();
        if !std::mem::take(&mut self.unsaved) {
            return;
        }
        if let Some(dir) = self.file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.file.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_vec(&self.rows).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.file);
        }
    }
}

/// The files of one scan in data/scanner: its receptions in the CSV of the
/// day, a line each, and all of them in a JSON of its own.
pub struct ScanLog {
    dir: PathBuf,
    started: i64,
    receptions: Vec<Reception>,
    /// How many of them are in the CSV.
    in_csv: usize,
    written: Instant,
}

impl ScanLog {
    pub fn new(data_dir: &Path, started: i64) -> ScanLog {
        ScanLog { dir: data_dir.join("scanner"), started, receptions: Vec::new(), in_csv: 0, written: Instant::now() }
    }

    pub fn add(&mut self, r: &Reception) {
        self.receptions.push(r.clone());
        if self.receptions.len() > RECEPTIONS {
            self.receptions.remove(0);
            self.in_csv = self.in_csv.saturating_sub(1);
        }
    }

    pub fn write_if_due(&mut self, rx: Option<&Location>) {
        if self.written.elapsed() > WRITE_EVERY {
            self.write(rx);
        }
    }

    /// The receptions since the last time to the files (`rx`: where the receiver is).
    pub fn write(&mut self, rx: Option<&Location>) {
        self.written = Instant::now();
        if self.in_csv >= self.receptions.len() {
            return;
        }
        let _ = std::fs::create_dir_all(&self.dir);
        let at = |t: i64| chrono::DateTime::from_timestamp(t, 0).map(crate::localtime::at);
        let clock = |t: i64| at(t).map(|x| x.format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
        if let Some(start) = at(self.started) {
            let log = scan_json(&self.receptions, self.started, rx, &clock);
            let file = self.dir.join(format!("scan-{}.json", start.format("%Y-%m-%d_%H%M%S")));
            let _ = std::fs::write(file, serde_json::to_vec_pretty(&log).unwrap_or_default());
        }
        let file = self.dir.join(format!("scan-{}.csv", crate::localtime::now().format("%Y-%m-%d")));
        let new = !file.exists();
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&file) {
            let mut out = if new { CSV_HEADER.to_string() } else { String::new() };
            for r in &self.receptions[self.in_csv..] {
                out.push_str(&csv_line(r, &clock));
            }
            if f.write_all(out.as_bytes()).is_ok() {
                self.in_csv = self.receptions.len();
            }
        }
    }
}

// (the transmitter's coordinates last: columns of older files keep their places)
const CSV_HEADER: &str = "time;channel;frequency;ueid;label;services;snr;main;sub;level;location;power;distance;azimuth;lat;lon\n";

fn csv_line(r: &Reception, clock: &dyn Fn(i64) -> String) -> String {
    let n = |v: Option<f64>, decimals: usize| v.map(|v| format!("{v:.decimals$}")).unwrap_or_default();
    format!(
        "{};{};{};{};{};{};{:.1};{};{};{};{};{};{};{};{};{}\n",
        clock(r.time),
        r.channel,
        view::khz(r.frequency).map(|f| f.to_string()).unwrap_or_default(),
        r.ueid,
        r.label,
        r.services,
        r.snr,
        r.main.map(|v| v.to_string()).unwrap_or_default(),
        r.sub.map(|v| v.to_string()).unwrap_or_default(),
        n(r.level, 1),
        r.location.clone().unwrap_or_default(),
        r.power.map(|v| v.to_string()).unwrap_or_default(),
        n(r.distance, 1),
        n(r.azimuth, 1),
        n(r.lat, 6),
        n(r.lon, 6),
    )
}

/// The JSON of a scan: each reception with the TII codes found and their
/// transmitters (the layout other DX tools read: per transmitter
/// "txLat"/"txLon", "rx" for the receiver; no coordinates are 0, as there).
/// `clock`: local time as text.
fn scan_json(receptions: &[Reception], started: i64, rx: Option<&Location>, clock: &dyn Fn(i64) -> String) -> Value {
    let mut tx: Vec<Value> = Vec::new();
    let mut last: Option<(i64, &str, &str)> = None;
    for r in receptions {
        let key = (r.time, r.channel.as_str(), r.ueid.as_str());
        if last != Some(key) {
            last = Some(key);
            tx.push(json!({
                "timestamp": clock(r.time), "frequency": view::khz(r.frequency), "ueid": r.ueid, "label": r.label,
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
        "application": {"name": "MagicDAB", "version": crate::radio::VERSION},
        "created": clock(now()),
        "scanStartTime": clock(started),
        "utc": false,
        "data": {"rx": {"lat": rx.map(|l| l.lat), "lon": rx.map(|l| l.lon), "alt": 0}, "tx": tx},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(time: i64, code: Option<(u8, u8)>, location: Option<&str>) -> Reception {
        Reception {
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

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("magicdab-dxlog-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("scanner")).unwrap();
        dir
    }

    /// (first, last, times, best SNR) of each row, by its code.
    fn rows(log: &DxLog) -> Vec<(Option<u8>, i64, i64, u32, f64)> {
        log.rows.iter().map(|r| (r.last.sub, r.first, r.last.time, r.count, r.best)).collect()
    }

    #[test]
    fn a_transmitter_has_one_row_however_often_it_is_heard() {
        let dir = folder("rows");
        let mut log = DxLog::load(&dir);
        log.add(heard(1000, Some((7, 1)), Some("Hill A")));
        log.add(heard(1000, Some((7, 2)), None));
        log.add(Reception { snr: 4.0, ..heard(1300, Some((7, 1)), Some("Hill A")) });
        log.add(Reception { snr: 15.5, ..heard(1200, None, None) });
        assert_eq!(rows(&log), [(Some(1), 1000, 1300, 2, 12.8), (Some(2), 1000, 1000, 1, 12.8), (None, 1200, 1200, 1, 15.5)]);
        // (the same code on another channel or of another multiplex is another transmitter)
        log.add(Reception { channel: "5C".into(), ..heard(1400, Some((7, 1)), None) });
        log.add(Reception { eid: 0x1F36, ueid: "E01F36".into(), ..heard(1400, Some((7, 1)), None) });
        assert_eq!(log.rows.len(), 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reception_that_goes_on_is_one() {
        let dir = folder("go-on");
        let mut log = DxLog::load(&dir);
        log.add(heard(1000, Some((7, 1)), None));
        log.go_on(Reception { snr: 14.0, ..heard(1060, Some((7, 1)), None) });
        log.go_on(heard(1120, Some((7, 1)), None));
        assert_eq!(rows(&log), [(Some(1), 1000, 1120, 1, 14.0)]);
        // (the list cleared meanwhile: it is there again)
        log.clear();
        log.go_on(heard(1180, Some((7, 1)), None));
        assert_eq!(rows(&log), [(Some(1), 1180, 1180, 1, 12.8)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_a_later_reception_did_not_bring_stays_known() {
        let dir = folder("known");
        let mut log = DxLog::load(&dir);
        log.add(Reception { country: Some("DE".into()), ..heard(1000, Some((7, 1)), Some("Hill A")) });
        log.add(Reception { ueid: "001F35".into(), label: String::new(), ..heard(1100, Some((7, 1)), None) });
        let r = &log.rows[0].last;
        assert_eq!((log.rows.len(), r.time, r.ueid.as_str(), r.label.as_str()), (1, 1100, "E01F35", "Example"));
        assert_eq!((r.country.as_deref(), r.location.as_deref(), r.distance), (Some("DE"), Some("Hill A"), Some(79.9)));
        // (the ECC that comes later is taken over)
        log.add(Reception { ueid: "001F35".into(), ..heard(1200, None, None) });
        log.add(heard(1300, None, None));
        assert_eq!((log.rows.len(), log.rows[1].last.ueid.as_str(), log.rows[1].count), (2, "E01F35", 2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_list_comes_back_after_a_restart() {
        let dir = folder("restart");
        let mut log = DxLog::load(&dir);
        log.add(heard(1000, Some((7, 1)), Some("Hill A")));
        log.add(heard(1100, Some((7, 1)), Some("Hill A")));
        log.save();
        let mut back = DxLog::load(&dir);
        assert_eq!(rows(&back), [(Some(1), 1000, 1100, 2, 12.8)]);
        assert!(log.first_time() && !back.first_time());
        assert!(back.news().is_none());
        // (nothing new: the file is left alone)
        std::fs::remove_file(&back.file).unwrap();
        back.save();
        assert!(!back.file.exists());
        // (not readable: an empty list)
        std::fs::write(&back.file, b"{broken").unwrap();
        assert!(DxLog::load(&dir).rows.is_empty());
        assert!(DxLog::load(&dir.join("elsewhere")).rows.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_list_with_a_row_per_reception_becomes_one_per_transmitter() {
        let dir = folder("old");
        let old = [
            heard(1000, Some((7, 1)), Some("Hill A")),
            heard(1100, None, None),
            Reception { snr: 14.0, ..heard(1200, Some((7, 1)), None) },
        ];
        std::fs::write(dir.join("scanner").join(FILE), serde_json::to_vec(&old).unwrap()).unwrap();
        let log = DxLog::load(&dir);
        assert!(log.first_time());
        assert_eq!(rows(&log), [(Some(1), 1000, 1200, 2, 14.0), (None, 1100, 1100, 1, 12.8)]);
        assert_eq!(log.rows[0].last.location.as_deref(), Some("Hill A"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_pages_get_what_changed() {
        let dir = folder("news");
        let mut log = DxLog::load(&dir);
        assert!(log.news().is_none());
        log.add(heard(1000, Some((7, 1)), None));
        log.add(heard(1000, Some((7, 2)), None));
        let v = log.news().unwrap();
        assert_eq!((v["type"].as_str(), v["rows"].as_array().unwrap().len()), (Some("dxRows"), 2));
        log.add(heard(1100, Some((7, 2)), None));
        let v = log.news().unwrap();
        let r = &v["rows"][0];
        assert_eq!((v["rows"].as_array().unwrap().len(), r["sub"].as_u64(), r["count"].as_u64()), (1, Some(2), Some(2)));
        assert_eq!((r["first"].as_i64(), r["time"].as_i64(), r["best"].as_f64()), (Some(1000), Some(1100), Some(12.8)));
        assert!(log.news().is_none());
        log.clear();
        assert_eq!(log.news().unwrap(), json!({"type": "dxResults", "results": []}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_transmitters_heard_longest_ago_leave_a_full_list() {
        let dir = folder("full");
        let mut log = DxLog::load(&dir);
        for i in 0..ROWS as u32 + 1 {
            log.add(Reception { eid: i as u16, ueid: format!("E0{i:04X}"), ..heard(5000 - i as i64, None, None) });
        }
        assert_eq!(log.rows.len(), ROWS);
        assert!(!log.rows.iter().any(|r| r.last.time == 5000 - ROWS as i64));
        assert_eq!(log.news().unwrap()["type"], "dxResults");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_csv_of_the_day_gets_each_reception_once() {
        let dir = folder("csv");
        let mut log = ScanLog::new(&dir, 1000);
        log.write(None);
        assert_eq!(std::fs::read_dir(dir.join("scanner")).unwrap().count(), 0);
        log.add(&heard(1000, Some((7, 1)), Some("Hill A")));
        log.add(&heard(1000, Some((7, 2)), None));
        log.write(None);
        log.add(&heard(1100, None, None));
        log.write(None);
        log.write(None);
        // (another scan of the same day goes on in the file)
        let mut next = ScanLog::new(&dir, 2000);
        next.add(&heard(2000, Some((7, 1)), None));
        next.write(None);
        let csv =
            std::fs::read_dir(dir.join("scanner")).unwrap().flatten().find(|f| f.path().extension().is_some_and(|e| e == "csv")).unwrap();
        let text = std::fs::read_to_string(csv.path()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 5);
        assert!(lines[0].starts_with("time;channel;"));
        assert!(lines[1].ends_with(";11B;218640;E01F35;Example;12;12.8;7;1;-3.1;Hill A;10;79.9;75.3;50.500000;20.500000"));
        assert!(lines[3].ends_with(";11B;218640;E01F35;Example;12;12.8;;;;;;;;;"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_json_of_a_scan_has_its_receptions_with_their_transmitters() {
        let all = [heard(1000, Some((7, 1)), Some("Hill A")), heard(1000, Some((7, 2)), None), heard(1100, None, None)];
        let rx = Location { lat: 50.0, lon: 20.0 };
        let log = scan_json(&all, 1000, Some(&rx), &|t| format!("t{t}"));
        assert_eq!(log["scanStartTime"], "t1000");
        assert_eq!(log["data"]["rx"], json!({"lat": 50.0, "lon": 20.0, "alt": 0}));
        let tx = log["data"]["tx"].as_array().unwrap();
        assert_eq!(tx.len(), 2);
        assert_eq!(
            (tx[0]["timestamp"].as_str(), tx[0]["ueid"].as_str(), tx[0]["numServices"].as_u64()),
            (Some("t1000"), Some("E01F35"), Some(12))
        );
        let codes = tx[0]["tii"].as_array().unwrap();
        assert_eq!((codes.len(), codes[0]["location"].as_str()), (2, Some("Hill A")));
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
