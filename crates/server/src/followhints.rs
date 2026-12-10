//! Where the station followed is near here, by the server map
//! (`GET /api/v1/follow`): the multiplexes the station lists of MagicDAB
//! servers have it on, with a transmitter, or a server receiving them, near.
//! Only with its setting on (off by default): the place goes out rounded to
//! cells of 0.1° (about 10 km), with the station. Asked on a thread of its
//! own when the follower watches a station in a cell without an answer;
//! answers stay on the disk for 30 days, so without the internet those of
//! before serve, and without any the follower goes on with its own lists.

use crate::servicelist::now;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DAY: i64 = 86400;
/// An answer is asked again after this long, and forgotten after `KEEP`.
const FRESH: i64 = 7 * DAY;
const KEEP: i64 = 30 * DAY;
/// Answers of an older form are asked again (still used until then).
const VERSION: u8 = 2;
/// Answers kept at most (the oldest go first).
const MAX_ENTRIES: usize = 2000;
const TIMEOUT: Duration = Duration::from_secs(10);
/// After a failed request the next one in a minute, doubling up to half an hour.
const RETRY: Duration = Duration::from_secs(60);
const RETRY_MAX: Duration = Duration::from_secs(1800);
/// The neighbouring cells serve too (an answer covers about 100 km).
const NEIGHBOURS: i32 = 3;

/// A multiplex the map has the station on.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HintMux {
    pub channel: String,
    pub eid: u16,
    pub label: String,
    /// The nearest of its transmitters or receiving servers.
    pub km: u32,
    /// The nearest server near here hearing it well: its SNR (dB) and how far (km).
    #[serde(default)]
    pub heard: Option<(f32, u32)>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Entry {
    at: i64,
    muxes: Vec<HintMux>,
    /// The form of the answer (`VERSION`; 0 before servers' SNRs came with it).
    #[serde(default)]
    v: u8,
}

#[derive(Clone, Debug, PartialEq)]
struct Want {
    map: String,
    cell: (i32, i32),
    station: String,
}

#[derive(Default)]
struct Shared {
    cache: BTreeMap<String, Entry>,
    want: Option<Want>,
}

fn cell(pos: (f64, f64)) -> (i32, i32) {
    ((pos.0 * 10.0).round() as i32, (pos.1 * 10.0).round() as i32)
}

fn key(station: &str, cell: (i32, i32)) -> String {
    format!("{station}|{},{}", cell.0, cell.1)
}

fn file(dir: &Path) -> PathBuf {
    dir.join("follow-hints.json")
}

/// The multiplexes of an answer of the map.
fn parse(v: &Value) -> Option<Vec<HintMux>> {
    let list = v["multiplexes"].as_array()?;
    Some(
        list.iter()
            .filter_map(|m| {
                Some(HintMux {
                    channel: m["channel"].as_str()?.to_uppercase(),
                    eid: u16::from_str_radix(m["eid"].as_str()?, 16).ok()?,
                    label: m["label"].as_str().unwrap_or("").trim().to_string(),
                    km: m["nearKm"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32,
                    // (nearest first)
                    heard: m["heard"]
                        .as_array()
                        .and_then(|h| h.first())
                        .and_then(|h| Some((h["snr"].as_f64()? as f32, h["km"].as_u64()?.min(u32::MAX as u64) as u32))),
                })
            })
            .collect(),
    )
}

pub struct Hints {
    shared: Arc<Mutex<Shared>>,
    wake: Sender<()>,
}

impl Hints {
    pub fn start(dir: &Path) -> Hints {
        let mut cache: BTreeMap<String, Entry> =
            std::fs::read_to_string(file(dir)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let t = now();
        cache.retain(|_, e| t - e.at <= KEEP);
        let shared = Arc::new(Mutex::new(Shared { cache, want: None }));
        let (wake, woken) = crossbeam_channel::bounded(1);
        let worker = Worker { shared: shared.clone(), dir: dir.to_path_buf(), failures: 0, next_try: None };
        if let Err(e) = std::thread::Builder::new().name("follow-hints".into()).spawn(move || worker.run(woken)) {
            log::warn!("follow: cannot start the map's hints: {e}");
        }
        Hints { shared, wake }
    }

    /// The follower watches `station` (ECC and SId, "E232A6") at `pos`: the
    /// map `map` is asked unless an answer for the cell is fresh.
    pub fn want(&self, map: &str, pos: (f64, f64), station: &str) {
        let c = cell(pos);
        {
            let mut g = self.shared.lock();
            if g.cache.get(&key(station, c)).is_some_and(|e| e.v >= VERSION && now() - e.at < FRESH) {
                return;
            }
            let w = Want { map: map.trim_end_matches('/').to_string(), cell: c, station: station.to_string() };
            if g.want.as_ref() == Some(&w) {
                return;
            }
            g.want = Some(w);
        }
        let _ = self.wake.try_send(());
    }

    /// The map's multiplexes of `station` near `pos`: the answer for its cell,
    /// else the one of the nearest cell around that has one.
    pub fn near(&self, pos: (f64, f64), station: &str) -> Vec<HintMux> {
        let c = cell(pos);
        let g = self.shared.lock();
        let mut best: Option<(i32, &Entry)> = None;
        for da in -NEIGHBOURS..=NEIGHBOURS {
            for db in -NEIGHBOURS..=NEIGHBOURS {
                if let Some(e) = g.cache.get(&key(station, (c.0 + da, c.1 + db))) {
                    let d = da * da + db * db;
                    if best.is_none_or(|(b, _)| d < b) {
                        best = Some((d, e));
                    }
                }
            }
        }
        best.map(|(_, e)| e.muxes.clone()).unwrap_or_default()
    }
}

struct Worker {
    shared: Arc<Mutex<Shared>>,
    dir: PathBuf,
    failures: u32,
    next_try: Option<Instant>,
}

impl Worker {
    fn run(mut self, woken: Receiver<()>) {
        loop {
            let wait = self.step();
            if let Err(RecvTimeoutError::Disconnected) = woken.recv_timeout(wait) {
                return;
            }
        }
    }

    fn step(&mut self) -> Duration {
        if let Some(t) = self.next_try {
            if Instant::now() < t {
                return t - Instant::now();
            }
        }
        let Some(w) = self.shared.lock().want.take() else { return Duration::from_secs(3600) };
        let url =
            format!("{}/api/v1/follow?lat={:.1}&lon={:.1}&station={}", w.map, w.cell.0 as f64 / 10.0, w.cell.1 as f64 / 10.0, w.station);
        match fetch(&url) {
            Ok(muxes) => {
                log::info!(
                    "follow: the map has {} near {:.1}, {:.1} on {}",
                    w.station,
                    w.cell.0 as f64 / 10.0,
                    w.cell.1 as f64 / 10.0,
                    if muxes.is_empty() {
                        "no multiplex".to_string()
                    } else {
                        muxes.iter().map(|m| m.channel.as_str()).collect::<Vec<_>>().join(", ")
                    }
                );
                self.failures = 0;
                self.next_try = None;
                let mut g = self.shared.lock();
                g.cache.insert(key(&w.station, w.cell), Entry { at: now(), muxes, v: VERSION });
                while g.cache.len() > MAX_ENTRIES {
                    let Some(oldest) = g.cache.iter().min_by_key(|(_, e)| e.at).map(|(k, _)| k.clone()) else { break };
                    g.cache.remove(&oldest);
                }
                if let Ok(txt) = serde_json::to_string(&g.cache) {
                    let p = file(&self.dir);
                    let tmp = p.with_extension("json.tmp");
                    if std::fs::write(&tmp, txt).is_ok() {
                        let _ = std::fs::rename(&tmp, p);
                    }
                }
                Duration::from_millis(100)
            }
            Err(e) => {
                // (no internet on the road: quietly later, the answers of before serve)
                self.failures += 1;
                let wait = (RETRY * 2u32.pow(self.failures.min(5) - 1)).min(RETRY_MAX);
                log::debug!("follow: the map not asked ({e}), again in {} s", wait.as_secs());
                self.next_try = Some(Instant::now() + wait);
                let mut g = self.shared.lock();
                g.want.get_or_insert(w);
                wait
            }
        }
    }
}

fn fetch(url: &str) -> Result<Vec<HintMux>, String> {
    let agent = format!("MagicDAB/{}", crate::radio::VERSION);
    let mut resp = ureq::get(url)
        .header("User-Agent", agent.as_str())
        .header("Accept", "application/json")
        .config()
        .timeout_global(Some(TIMEOUT))
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .call()
        .map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    let data = resp.body_mut().with_config().limit(256 << 10).read_to_vec().map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
    parse(&v).ok_or_else(|| "no multiplexes in the answer".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_answer_of_the_map() {
        let v = json!({"multiplexes": [
            {"channel": "11a", "eid": "31B3", "label": " Polskie Radio ", "nearKm": 18,
             "heard": [{"id": "x", "name": "A", "km": 6, "snr": 22.5}, {"id": "y", "name": "B", "km": 27, "snr": 17.2}]},
            {"channel": "11B", "eid": "3153", "label": "Polskie Radio", "nearKm": 60, "heard": []},
            {"channel": "5B", "eid": "zz"},
        ]});
        assert_eq!(
            parse(&v).unwrap(),
            vec![
                HintMux { channel: "11A".into(), eid: 0x31B3, label: "Polskie Radio".into(), km: 18, heard: Some((22.5, 6)) },
                HintMux { channel: "11B".into(), eid: 0x3153, label: "Polskie Radio".into(), km: 60, heard: None },
            ]
        );
        assert!(parse(&json!({})).is_none());
    }

    #[test]
    fn cells_of_a_tenth_of_a_degree_and_their_neighbours() {
        assert_eq!(cell((49.8405, 19.0891)), (498, 191));
        // (no thread: nothing asks a map here)
        let (wake, _woken) = crossbeam_channel::bounded(1);
        let h = Hints { shared: Arc::new(Mutex::new(Shared::default())), wake };
        let mux = HintMux { channel: "11A".into(), eid: 0x31B3, label: "Polskie Radio".into(), km: 18, heard: None };
        h.shared.lock().cache.insert(key("E232A6", (498, 191)), Entry { at: now(), muxes: vec![mux.clone()], v: VERSION });
        assert_eq!(h.near((49.84, 19.09), "E232A6"), vec![mux.clone()]);
        // a cell next to it, without an answer of its own
        assert_eq!(h.near((49.99, 19.2), "E232A6"), vec![mux]);
        assert!(h.near((51.0, 19.0), "E232A6").is_empty());
        assert!(h.near((49.84, 19.09), "E23211").is_empty());
        // fresh: nothing to ask
        h.want("https://map.example", (49.84, 19.09), "E232A6");
        assert!(h.shared.lock().want.is_none());
        h.want("https://map.example/", (50.5, 19.09), "E232A6");
        assert_eq!(h.shared.lock().want.as_ref().map(|w| (w.map.as_str(), w.cell)), Some(("https://map.example", (505, 191))));
        // an answer of before the servers' SNRs: used, but asked again
        h.shared.lock().want = None;
        h.shared.lock().cache.get_mut(&key("E232A6", (498, 191))).unwrap().v = 0;
        assert_eq!(h.near((49.84, 19.09), "E232A6").len(), 1);
        h.want("https://map.example", (49.84, 19.09), "E232A6");
        assert_eq!(h.shared.lock().want.as_ref().map(|w| w.cell), Some((498, 191)));
    }
}
