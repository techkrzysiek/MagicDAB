//! Service logos and service information from SPI (received over the air)
//! and RadioDNS (internet), stored on disk and offered to the web clients.

use magicdab_dab::ensemble::Ensemble;
use magicdab_dab::mot::{Issues, MotIssue, MotObject};
use magicdab_dab::spi::{self, LogoRef, ServiceInfo};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogoVariant {
    pub id: String,
    pub sid: u32,
    pub ecc: u8,
    pub width: u16,
    pub height: u16,
    pub mime: String,
    /// "SPI" or "RadioDNS"
    pub source: String,
    pub size: usize,
    /// Unix time of reception.
    pub received: i64,
    /// MOT content name or URL.
    pub url: String,
    pub file: String,
    /// A multiplex's own logo (its EId in `sid`), not a station's: an EId can
    /// be the SId of a station (London S, C225, and BBC Radio 5 Live, issue #18).
    #[serde(default, skip_serializing_if = "is_false")]
    pub ensemble: bool,
    /// The station the logo is of (RadioDNS: fetched for; SPI: its label on
    /// the multiplex that sent it) and that multiplex (RadioDNS: the one the
    /// station was received on). Used only where one SId and ECC is given to
    /// two stations (`for_station`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eid: Option<u16>,
}

/// The logos of one station among those kept under its SId and ECC: all of
/// them, unless the SId is given to two stations here (`conflict`,
/// ServiceList::sid_conflict). Then those its own multiplex sent (`eid`), else
/// those whose station name is nearest its label, at least half alike: SPI
/// may write a name a little otherwise ("KITE 101!" for "KITE101!"). None when
/// nothing is sure (KITE101! and MÖWE JAZZ, both C5A7).
/// As forStation of the web (logo.tsx).
pub fn for_station<'a>(list: Vec<&'a LogoVariant>, label: Option<&str>, eid: Option<u16>, conflict: bool) -> Vec<&'a LogoVariant> {
    if !conflict {
        return list;
    }
    if let Some(e) = eid {
        let own: Vec<&LogoVariant> = list.iter().copied().filter(|v| v.eid == Some(e)).collect();
        if !own.is_empty() {
            return own;
        }
    }
    let Some(label) = label else { return Vec::new() };
    let score = |v: &LogoVariant| v.label.as_deref().map_or(0.0, |l| crate::radiodns::similar(l, label));
    let best = list.iter().map(|v| score(v)).fold(0.0, f64::max);
    if best < 0.5 {
        return Vec::new();
    }
    list.into_iter().filter(|v| score(v) >= best - 1e-9).collect()
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceText {
    pub short_name: Option<String>,
    pub medium_name: Option<String>,
    pub long_name: Option<String>,
    pub description: Option<String>,
    pub links: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Programme {
    pub start: i64,
    pub duration: i64,
    pub name: String,
    pub description: Option<String>,
    pub genres: Vec<String>,
}

/// Parse an ISO 8601 date/time with offset into Unix time.
pub fn parse_iso(s: &str) -> Option<i64> {
    let (date, rest) = s.split_once('T')?;
    let mut d = date.split('-');
    let (y, m, dd): (i64, i64, i64) = (d.next()?.parse().ok()?, d.next()?.parse().ok()?, d.next()?.parse().ok()?);
    let (time, tz) = match rest.find(['+', '-', 'Z']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "Z"),
    };
    let mut t = time.split(':');
    let hh: i64 = t.next()?.parse().ok()?;
    let mi: i64 = t.next().unwrap_or("0").parse().ok()?;
    let ss: i64 = t.next().unwrap_or("0").split('.').next()?.parse().ok()?;
    let offset = if tz == "Z" || tz.is_empty() {
        0
    } else {
        let sign = if tz.starts_with('-') { -1 } else { 1 };
        let mut p = tz[1..].split(':');
        let oh: i64 = p.next()?.parse().ok()?;
        let om: i64 = p.next().unwrap_or("0").parse().ok()?;
        sign * (oh * 3600 + om * 60)
    };
    // days from civil (Howard Hinnant)
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + dd - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hh * 3600 + mi * 60 + ss - offset)
}

/// "PT1H30M", "PT3600S" -> seconds
pub fn parse_duration(s: &str) -> Option<i64> {
    let s = s.strip_prefix("PT")?;
    let mut total = 0i64;
    let mut num = String::new();
    for c in s.chars() {
        match c {
            '0'..='9' | '.' => num.push(c),
            'H' => {
                total += num.parse::<f64>().ok()? as i64 * 3600;
                num.clear();
            }
            'M' => {
                total += num.parse::<f64>().ok()? as i64 * 60;
                num.clear();
            }
            'S' => {
                total += num.parse::<f64>().ok()? as i64;
                num.clear();
            }
            _ => return None,
        }
    }
    Some(total)
}

/// The programmes of a PI document into a programme guide (SId in hex ->
/// programmes by start time). Each goes under the SId of its bearer, the
/// scope's otherwise; `sid` puts them all under one (a RadioDNS file is of
/// one service and its bearers may be of other systems).
fn add_programmes(epg: &mut HashMap<String, Vec<Programme>>, doc: &spi::Element, scope_hint: Option<&str>, sid: Option<u32>, now: i64) {
    let mut scopes = Vec::new();
    doc.find_all("serviceScope", &mut scopes);
    let default_bearer = scopes.first().and_then(|s| s.attr("id")).map(|s| s.to_string()).or(scope_hint.map(|s| s.to_string()));
    let mut programmes = Vec::new();
    doc.find_all("programme", &mut programmes);
    let mut found: Vec<(u32, Programme)> = Vec::new();
    for p in programmes {
        // (the long name first: the medium one is cut at 16 characters)
        let name = p
            .child("longName")
            .or_else(|| p.child("mediumName"))
            .or_else(|| p.child("shortName"))
            .and_then(|e| e.text())
            .unwrap_or("")
            .trim()
            .to_string();
        let mut descs = Vec::new();
        p.find_all("shortDescription", &mut descs);
        p.find_all("longDescription", &mut descs);
        let description = descs.first().and_then(|e| e.text()).map(|s| s.trim().to_string());
        let mut genres = Vec::new();
        p.find_all("genre", &mut genres);
        let genres: Vec<String> = genres.iter().filter_map(|g| g.attr("href").or_else(|| g.text()).map(|s| s.to_string())).collect();
        let mut locations = Vec::new();
        p.find_all("location", &mut locations);
        for loc in locations {
            let Some(time) = loc.child("time") else { continue };
            let Some(start) = time.attr("time").and_then(parse_iso) else { continue };
            let duration = time.attr("duration").and_then(parse_duration).unwrap_or(0);
            let sid = match sid {
                Some(sid) => sid,
                None => {
                    let bearer = loc.child("bearer").and_then(|b| b.attr("id")).map(|s| s.to_string()).or_else(|| default_bearer.clone());
                    let Some((_ecc, _eid, sid, scids)) = bearer.as_deref().and_then(spi::parse_bearer) else { continue };
                    if scids != 0 {
                        continue;
                    }
                    sid
                }
            };
            found.push((sid, Programme { start, duration, name: name.clone(), description: description.clone(), genres: genres.clone() }));
        }
    }
    // a RadioDNS file is the schedule of its time: what it no longer lists there is gone
    if let Some(sid) = sid {
        let from = found.iter().map(|(_, p)| p.start).min();
        let to = found.iter().map(|(_, p)| p.start + p.duration.max(1)).max();
        if let (Some(from), Some(to), Some(list)) = (from, to, epg.get_mut(&format!("{sid:X}"))) {
            list.retain(|x| x.start < from || x.start >= to);
        }
    }
    for (sid, p) in found {
        let list = epg.entry(format!("{sid:X}")).or_default();
        if list.iter().any(|x| x.start == p.start && x.name == p.name) {
            continue;
        }
        list.retain(|x| x.start != p.start);
        list.push(p);
        list.sort_by_key(|x| x.start);
    }
    // forget old programmes; a schedule that is all old (some broadcasters
    // send one of long ago) keeps its last day, shown as outdated
    for list in epg.values_mut() {
        if list.iter().any(|x| x.start + x.duration > now - 2 * 86400) {
            list.retain(|x| x.start + x.duration > now - 2 * 86400);
        } else if let Some(last) = list.iter().map(|x| x.start + x.duration).max() {
            list.retain(|x| x.start + x.duration > last - 86400);
        }
    }
}

/// A service information document (SI, PI) as received, kept as XML.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpiDoc {
    pub id: String,
    /// "SPI" (over the air) or "RadioDNS"
    pub source: String,
    /// Root element: serviceInformation, epg, ...
    pub kind: String,
    /// MOT content name or URL.
    pub url: String,
    /// Ensemble (over the air) or host (RadioDNS).
    pub scope: String,
    pub received: i64,
    /// Size of the document as transmitted (binary or XML).
    pub size: usize,
    /// Number of services (SI) or programmes (PI).
    pub items: usize,
    /// Hash of the XML (unchanged repetitions of a carousel are not stored again).
    #[serde(default)]
    pub hash: String,
}

const MAX_DOCS: usize = 120;

/// How long the documents of a multiplex wait for its ECC (FIG 0/9): one that
/// sends none gives them without it after that.
const ECC_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether two documents are of one multiplex, of which the first came without
/// its ECC: "MUX A (001234)" and "MUX A (E11234)".
fn without_ecc_of(d: &SpiDoc, other: &SpiDoc) -> bool {
    let id = |d: &SpiDoc| d.scope.strip_suffix(')').and_then(|s| s.rsplit_once('(')).map(|(_, id)| id.to_string());
    let (Some(a), Some(b)) = (id(d), id(other)) else { return false };
    d.source == "SPI" && other.source == "SPI" && a.len() == 6 && b.len() == 6 && a[..2] == *"00" && b[..2] != *"00" && a[2..] == b[2..]
}

fn doc_id(key: &str) -> String {
    // FNV-1a
    let mut h: u64 = 0xcbf29ce484222325;
    for b in key.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    #[serde(default)]
    docs: Vec<SpiDoc>,
    logos: Vec<LogoVariant>,
    #[serde(default)]
    texts: HashMap<String, ServiceText>,
    /// SId (hex) -> programmes sorted by start time
    #[serde(default)]
    epg: HashMap<String, Vec<Programme>>,
    /// The same from RadioDNS (the internet), apart from what came over the air.
    #[serde(default)]
    epg_radiodns: HashMap<String, Vec<Programme>>,
}

/// The SPI diagnostics of a multiplex: what the MOT decoder noticed, what
/// the documents and the logos show.
#[derive(Default)]
struct Health {
    directory: Arc<Vec<String>>,
    mot: Vec<MotIssue>,
    /// How the FIC signals the component the carousel comes in.
    signalling: Vec<MotIssue>,
    document: Issues,
    logos: Issues,
}

/// A logo against what the SI says of it: a PNG of its size, not interlaced
/// nor of 16 bits; an alpha channel, an ICC profile and legacy logos over
/// 5 kB (the ODR SPI tools keep them under that) are worth knowing.
fn logo_issues(l: &LogoRef, data: &[u8]) -> Vec<MotIssue> {
    let mut out = Vec::new();
    let name = l.url.clone();
    let png = data.starts_with(b"\x89PNG\r\n\x1a\n");
    if !png {
        // (declared a PNG, or nothing declared and no JPEG either)
        let declared = l.mime.as_deref();
        if declared == Some("image/png") || (declared.is_none() && sniff_mime(data) != "image/jpeg") {
            out.push(MotIssue::new(1, "notPng", name).text(sniff_mime(data)));
        }
        return out;
    }
    if data.len() >= 29 {
        let (w, h) =
            (u32::from_be_bytes([data[16], data[17], data[18], data[19]]), u32::from_be_bytes([data[20], data[21], data[22], data[23]]));
        let (depth, colour, interlace) = (data[24], data[25], data[28]);
        if l.width > 0 && (w, h) != (l.width as u32, l.height as u32) {
            out.push(MotIssue::new(1, "logoSize", name.clone()).ab(l.width as u64, l.height as u64).text(format!("{w}×{h}")));
        }
        if interlace != 0 {
            out.push(MotIssue::new(1, "pngInterlace", name.clone()));
        }
        if depth == 16 {
            out.push(MotIssue::new(1, "png16", name.clone()));
        }
        if colour == 4 || colour == 6 {
            out.push(MotIssue::new(0, "pngAlpha", name.clone()));
        }
    }
    if data.windows(4).any(|c| c == b"iCCP") {
        out.push(MotIssue::new(0, "pngIccp", name.clone()));
    }
    let legacy =
        matches!(l.kind.as_deref(), Some("logo_colour_square" | "logo_colour_rectangle" | "logo_mono_square" | "logo_mono_rectangle"));
    if legacy && data.len() > 5000 {
        out.push(MotIssue::new(0, "logoBytes", name).ab(data.len() as u64, 5000));
    }
    out
}

/// Two addresses of one logo: by the file name ("cho.png" and "/cho.png").
fn same_file(a: &str, b: &str) -> bool {
    let file = |url: &str| url.rsplit('/').next().unwrap_or(url).to_ascii_lowercase();
    a == b || file(a) == file(b)
}

/// The names of an SI entry, to compare.
fn names_of(s: &ServiceInfo) -> Vec<String> {
    [&s.short_name, &s.medium_name, &s.long_name].into_iter().flatten().map(|n| crate::radiodns::name_key(n)).collect()
}

/// The entries of an SI document that are the station's, of those that carry
/// its SId: the ones named most like its label. All of them when none is, or
/// with no label known.
fn own_entries<'a>(entries: Vec<&'a ServiceInfo>, label: Option<&str>) -> Vec<&'a ServiceInfo> {
    use crate::radiodns::{name_key, similar};
    let Some(key) = label.map(name_key).filter(|k| !k.is_empty()) else { return entries };
    // (the very name before one that holds it: "Kite" and "Kite North")
    let score = |s: &ServiceInfo| names_of(s).iter().map(|n| if *n == key { 2.0 } else { similar(n, &key) }).fold(0.0, f64::max);
    let best = entries.iter().map(|s| score(s)).fold(0.0, f64::max);
    if best < 0.5 {
        return entries;
    }
    entries.into_iter().filter(|s| score(s) == best).collect()
}

pub struct SpiStore {
    dir: PathBuf,
    index: Index,
    /// Objects of the SPI carousels received in this session (content name -> data).
    objects: HashMap<String, (String, Arc<Vec<u8>>)>,
    /// The SI of the stations of the documents decoded since it was last
    /// taken: (ECC, SId, fields), for the change log (sichanges.rs).
    pub si_seen: Vec<(u8, u32, crate::sichanges::SiFields)>,
    /// The broadcast logos as they came: (ECC, SId, size "600×600", hash of
    /// the picture), for the change log as well.
    pub logo_seen: Vec<(u8, u32, String, String)>,
    /// The stations (ECC, SId) whose SId the SI gives to entries of different
    /// names, the station's own one known: what the change log knows of them
    /// may be of the other one.
    pub si_shared: Vec<(u8, u32)>,
    /// As si_shared, the station's own entry not known yet (no label): not for
    /// the change log.
    si_unsure: HashSet<(u8, u32)>,
    /// Logo references from SI documents waiting for their MOT object: (SId,
    /// or EId of a multiplex's own logo, ECC, a multiplex's own, the logo).
    pending: Vec<(u32, u8, bool, LogoRef)>,
    /// The logos each SI document lists for a station ((ECC, SId) -> document
    /// -> logos): a logo goes only when no document describing the station
    /// lists it. The documents of two multiplexes carrying a station may list
    /// different ones.
    si_logos: HashMap<(u8, u32), HashMap<String, Vec<LogoRef>>>,
    /// The documents of multiplexes whose ECC is not received yet (EId, since
    /// when, the document): decoded once it is.
    waiting: Vec<(u16, std::time::Instant, MotObject)>,
    /// What is wrong with the SPI carousel of each multiplex (UEId): the
    /// SPI diagnostics of the interface.
    health: HashMap<u32, Health>,
    pub documents: u64,
    /// The document list changed since it was last sent.
    pub docs_dirty: bool,
    /// Since when the index on disk is older than the one here.
    unsaved: Option<std::time::Instant>,
}

fn ext_for(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        _ => "bin",
    }
}

/// The media types pictures go out under (logos, slides): the ones
/// `sniff_mime` tells by the first bytes.
pub fn is_picture_mime(mime: &str) -> bool {
    matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp")
}

/// What a picture is by its first bytes; anything else is
/// application/octet-stream. The type a broadcaster or its server names is
/// never passed on: a page shows what it gets as that type, and a picture
/// that is a document (SVG, HTML) runs scripts as this server's page.
pub fn sniff_mime(data: &[u8]) -> &'static str {
    if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if data.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else if data.starts_with(b"GIF8") {
        "image/gif"
    } else if data.starts_with(b"BM") && data.len() > 54 {
        "image/bmp"
    } else if data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "application/octet-stream"
    }
}

/// Width and height of PNG / JPEG / GIF images.
pub fn image_size(data: &[u8]) -> Option<(u16, u16)> {
    if data.len() > 24 && data.starts_with(&[0x89, b'P', b'N', b'G']) {
        let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        return Some((w as u16, h as u16));
    }
    if data.len() > 10 && data.starts_with(b"GIF8") {
        return Some((u16::from_le_bytes([data[6], data[7]]), u16::from_le_bytes([data[8], data[9]])));
    }
    if data.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2;
        while i + 9 < data.len() {
            if data[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = data[i + 1];
            let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
            if (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC {
                let h = u16::from_be_bytes([data[i + 5], data[i + 6]]);
                let w = u16::from_be_bytes([data[i + 7], data[i + 8]]);
                return Some((w, h));
            }
            i += 2 + len;
        }
    }
    None
}

impl SpiStore {
    pub fn load(data_dir: &Path) -> Self {
        let dir = data_dir.join("logos");
        let _ = std::fs::create_dir_all(&dir);
        let mut index: Index =
            std::fs::read_to_string(dir.join("index.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        // logos kept by a version that took the type a broadcaster named
        // (an SVG, anything called image/...): each is what its bytes say, and
        // what is no picture is gone, with its file
        let before = index.logos.len();
        let mut renamed = false;
        index.logos.retain_mut(|v| {
            if is_picture_mime(&v.mime) {
                return true;
            }
            let inside = !v.file.contains(['/', '\\']);
            let kind = if inside { std::fs::read(dir.join(&v.file)).ok().map(|d| sniff_mime(&d)) } else { None };
            match kind.filter(|k| is_picture_mime(k)) {
                Some(k) => {
                    v.mime = k.to_string();
                    renamed = true;
                    true
                }
                None => {
                    if inside {
                        let _ = std::fs::remove_file(dir.join(&v.file));
                    }
                    false
                }
            }
        });
        let dropped = before - index.logos.len();
        if dropped > 0 {
            log::info!("{dropped} logo(s) that are no PNG, JPEG, GIF, WebP or BMP picture removed");
        }
        // documents kept without the multiplex they are of, and the ones without
        // its ECC that are there with it too
        let all = index.docs.clone();
        index.docs.retain(|d| {
            let twice = d.source == "SPI" && d.scope.ends_with("(000000)") || all.iter().any(|o| without_ecc_of(d, o));
            if twice {
                let _ = std::fs::remove_file(data_dir.join("spi").join(format!("{}.xml", d.id)));
            }
            !twice
        });
        let fewer_docs = index.docs.len() < all.len();
        SpiStore {
            dir,
            index,
            objects: HashMap::new(),
            pending: Vec::new(),
            si_logos: HashMap::new(),
            si_seen: Vec::new(),
            logo_seen: Vec::new(),
            si_shared: Vec::new(),
            si_unsure: HashSet::new(),
            waiting: Vec::new(),
            health: HashMap::new(),
            documents: 0,
            docs_dirty: false,
            // (written as it is now soon)
            unsaved: (dropped > 0 || renamed || fewer_docs).then(std::time::Instant::now),
        }
    }

    /// The index (with the whole programme guide) is written at most every 10 s:
    /// while a carousel comes in it changes with every object.
    fn index_changed(&mut self) {
        self.unsaved.get_or_insert_with(std::time::Instant::now);
    }

    pub fn save_if_due(&mut self) {
        if self.unsaved.is_some_and(|t| t.elapsed() > std::time::Duration::from_secs(10)) {
            self.save();
        }
    }

    /// Write the index now if it changed (before the program ends).
    pub fn flush(&mut self) {
        if self.unsaved.is_some() {
            self.save();
        }
    }

    fn save(&mut self) {
        self.unsaved = None;
        // (atomically: a power cut while writing must not lose the index)
        if let Ok(s) = serde_json::to_string(&self.index) {
            let tmp = self.dir.join("index.json.tmp");
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(&tmp, self.dir.join("index.json"));
            }
        }
    }

    pub fn clear_session(&mut self) {
        self.objects.clear();
        self.pending.clear();
    }

    /// Store a logo image (a picture by its bytes: PNG, JPEG, GIF, WebP,
    /// BMP); returns true when something changed.
    #[cfg(test)]
    pub fn add_logo(&mut self, sid: u32, ecc: u8, width: u16, height: u16, data: &[u8], source: &str, url: &str) -> bool {
        self.put_logo(sid, ecc, false, width, height, data, source, url, None, None)
    }

    /// A logo from RadioDNS, with the station it was fetched for: its name and
    /// the ensemble it was received on.
    #[allow(clippy::too_many_arguments)]
    pub fn add_radiodns_logo(
        &mut self,
        sid: u32,
        ecc: u8,
        label: Option<&str>,
        eid: Option<u16>,
        width: u16,
        height: u16,
        data: &[u8],
        url: &str,
    ) -> bool {
        self.put_logo(sid, ecc, false, width, height, data, "RadioDNS", url, label, eid)
    }

    /// Store a multiplex's own logo (SPI), apart from those of the stations
    /// (the carousel does it in `on_object`; for the tests).
    #[cfg(test)]
    pub fn add_ensemble_logo(&mut self, eid: u16, ecc: u8, width: u16, height: u16, data: &[u8], url: &str) -> bool {
        self.put_logo(eid as u32, ecc, true, width, height, data, "SPI", url, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn put_logo(
        &mut self,
        sid: u32,
        ecc: u8,
        ensemble: bool,
        width: u16,
        height: u16,
        data: &[u8],
        source: &str,
        url: &str,
        label: Option<&str>,
        eid: Option<u16>,
    ) -> bool {
        if data.is_empty() || data.len() > 2_000_000 {
            return false;
        }
        // (what it is, not what it is said to be: only a picture is kept; a
        // server named by a broadcaster may answer with anything)
        let mime = sniff_mime(data).to_string();
        if !is_picture_mime(&mime) {
            return false;
        }
        let (w, h) = image_size(data).unwrap_or((width, height));
        let mut id = format!("{}{ecc:02x}{sid:04x}-{w}x{h}-{}", if ensemble { "ens-" } else { "" }, source.to_lowercase());
        // (another station's logo of this size under the same SId: both kept,
        // this one under its multiplex or name)
        if let (Some(l), Some(v)) = (label, self.index.logos.iter().find(|v| v.id == id)) {
            if v.label.as_deref().is_some_and(|o| !crate::radiodns::same_station(o, l)) {
                id = match eid {
                    Some(e) => format!("{id}-{e:04x}"),
                    None => format!("{id}-{}", crate::radiodns::name_key(l)),
                };
            }
        }
        let file = format!("{id}.{}", ext_for(&mime));
        // (two logos of this size in the SI of the station: the one kept stays
        // while it is listed, they do not take turns)
        if source == "SPI" && !ensemble && self.index.logos.iter().any(|v| v.id == id && self.listed_beside(ecc, sid, &v.url, url)) {
            return false;
        }
        if source == "SPI" && !ensemble && !self.si_unsure.contains(&(ecc, sid)) {
            use sha2::Digest;
            let hash: String = sha2::Sha256::digest(data).iter().take(8).map(|b| format!("{b:02x}")).collect();
            self.logo_seen.push((ecc, sid, format!("{w}×{h}"), hash));
            if self.logo_seen.len() > 500 {
                self.logo_seen.remove(0);
            }
        }
        if let Some(v) = self.index.logos.iter().find(|v| v.id == id) {
            // the same picture again (a new one under the same name and size
            // replaces it)
            if v.size == data.len()
                && v.url == url
                && v.label.as_deref() == label
                && std::fs::read(self.dir.join(&v.file)).is_ok_and(|d| d == data)
            {
                return false;
            }
        }
        if std::fs::write(self.dir.join(&file), data).is_err() {
            return false;
        }
        // (a replaced picture of another type leaves no file behind)
        for v in self.index.logos.iter().filter(|v| v.id == id && v.file != file) {
            let _ = std::fs::remove_file(self.dir.join(&v.file));
        }
        self.index.logos.retain(|v| v.id != id);
        self.index.logos.push(LogoVariant {
            id,
            sid,
            ecc,
            width: w,
            height: h,
            mime,
            source: source.to_string(),
            size: data.len(),
            received: crate::servicelist::now(),
            url: url.to_string(),
            file,
            ensemble,
            label: label.map(str::to_string),
            eid,
        });
        self.index_changed();
        if source == "SPI" {
            let of = if ensemble { "of the multiplex " } else { "" };
            log::info!("SPI logo {of}{ecc:02X}{sid:04X} {w}x{h} ({} bytes, {url})", data.len());
        }
        true
    }

    /// The SI of one multiplex lists both logos for the station, `kept` and
    /// `new`: two different files.
    fn listed_beside(&self, ecc: u8, sid: u32, kept: &str, new: &str) -> bool {
        if same_file(kept, new) {
            return false;
        }
        let Some(docs) = self.si_logos.get(&(ecc, sid)) else { return false };
        // (documents by their multiplex: "spi:E11234:SI")
        let listing = |url: &str| -> HashSet<&str> {
            docs.iter().filter(|(_, l)| l.iter().any(|l| same_file(&l.url, url))).filter_map(|(k, _)| k.split(':').nth(1)).collect()
        };
        !listing(kept).is_disjoint(&listing(new))
    }

    /// The logos of a station its SPI no longer lists (`listed`: the ones it
    /// has now) are gone, also those still waiting for their picture.
    fn drop_unlisted_logos(&mut self, ecc: u8, sid: u32, listed: &[LogoRef]) -> bool {
        let has = |url: &str| listed.iter().any(|l| same_file(&l.url, url));
        self.pending.retain(|(ps, pe, pens, pl)| *pens || *ps != sid || *pe != ecc || has(&pl.url));
        let (gone, keep): (Vec<LogoVariant>, Vec<LogoVariant>) = std::mem::take(&mut self.index.logos)
            .into_iter()
            .partition(|v| v.source == "SPI" && !v.ensemble && v.sid == sid && v.ecc == ecc && !has(&v.url));
        self.index.logos = keep;
        for v in &gone {
            let _ = std::fs::remove_file(self.dir.join(&v.file));
            log::info!("SPI logo {ecc:02X}{sid:04X} {}x{} is no longer sent ({})", v.width, v.height, v.url);
        }
        if !gone.is_empty() {
            self.index_changed();
        }
        !gone.is_empty()
    }

    /// The name of a service from SPI / RadioDNS (medium, long or short name).
    pub fn service_name(&self, ecc: u8, sid: u32) -> Option<String> {
        let t = self.index.texts.get(&format!("{ecc:02x}{sid:04x}"))?;
        t.medium_name.clone().or_else(|| t.long_name.clone()).or_else(|| t.short_name.clone()).filter(|n| !n.trim().is_empty())
    }

    pub fn set_text(&mut self, ecc: u8, sid: u32, text: ServiceText) -> bool {
        let key = format!("{ecc:02x}{sid:04x}");
        let changed =
            self.index.texts.get(&key).map(|t| serde_json::to_string(t).ok() != serde_json::to_string(&text).ok()).unwrap_or(true);
        if changed {
            self.index.texts.insert(key, text);
            self.index_changed();
        }
        changed
    }

    /// The multiplex as its receiver knows it now, `new` when it was just
    /// identified: the documents that waited for its ECC. Returns true when logos
    /// changed.
    pub fn on_ensemble(&mut self, ens: &Ensemble, new: bool) -> bool {
        let Some(eid) = ens.eid.filter(|_| !self.waiting.is_empty()) else { return false };
        if new {
            self.waiting.retain(|w| w.0 != eid);
        }
        if ens.ecc.is_none() {
            return false;
        }
        let (now, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiting).into_iter().partition(|w| w.0 == eid);
        self.waiting = later;
        now.iter().fold(false, |changed, (_, _, object)| self.take_object(ens, object) | changed)
    }

    /// Handle a MOT object of an SPI channel. Returns true when logos changed.
    pub fn on_object(&mut self, ens: &Ensemble, object: &MotObject) -> bool {
        // (the rest of the multiplex before a change of the channel)
        let Some(eid) = ens.eid else { return false };
        if ens.ecc.is_none() && object.content_type == 7 {
            let since = self.waiting.iter().filter(|w| w.0 == eid).map(|w| w.1).min().unwrap_or_else(std::time::Instant::now);
            if since.elapsed() < ECC_WAIT {
                self.waiting.retain(|w| w.0 != eid || w.2.content_name != object.content_name || w.2.transport_id != object.transport_id);
                self.waiting.push((eid, since, object.clone()));
                if self.waiting.len() > MAX_DOCS {
                    self.waiting.remove(0);
                }
                return false;
            }
        }
        let changed = self.on_ensemble(ens, false);
        self.take_object(ens, object) | changed
    }

    fn take_object(&mut self, ens: &Ensemble, object: &MotObject) -> bool {
        let mut changed = false;
        let ueid = ens.ueid().unwrap_or(0);
        self.note_mot_issues(ueid, object);
        if object.content_type == 7 {
            // binary encoded SPI document
            let (doc, problems) = spi::decode_checked(&object.body, ueid);
            self.note_document(ueid, object, doc.as_ref(), &problems);
            if let Some(doc) = doc {
                self.documents += 1;
                let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
                doc.to_xml(&mut xml, 0);
                let scope = format!("{} ({:06X})", ens.label.as_ref().map(|l| l.text.as_str()).unwrap_or(""), ueid);
                let name =
                    if object.content_name.is_empty() { format!("transport {}", object.transport_id) } else { object.content_name.clone() };
                self.forget_gone_docs(ueid, &object.directory_names, &doc.name, &name);
                self.add_doc("SPI", &format!("spi:{ueid:06X}:{name}"), &doc.name, &name, &scope, object.body.len(), &xml);
                if doc.name == "epg" {
                    let scope = object.param(0x27).and_then(|d| String::from_utf8(d.to_vec()).ok());
                    changed |= self.add_epg(&doc, scope.as_deref());
                }
                if doc.name == "serviceInformation" {
                    changed |= self.add_si(ens, ueid, &name, &doc);
                }
            }
        } else if !object.content_name.is_empty() {
            self.objects.insert(object.content_name.clone(), (object.mime_type(), Arc::new(object.body.clone())));
            if self.objects.len() > 400 {
                // keep memory bounded
                let k = self.objects.keys().next().cloned();
                if let Some(k) = k {
                    self.objects.remove(&k);
                }
            }
        }
        // resolve logo references with received objects
        let mut resolved = Vec::new();
        for (i, (sid, ecc, ens, l)) in self.pending.iter().enumerate() {
            let name = l.url.trim_start_matches('/');
            let obj = self.objects.get(&l.url).or_else(|| self.objects.get(name));
            if let Some((_, data)) = obj {
                resolved.push((i, *sid, *ecc, *ens, l.clone(), data.clone()));
            }
        }
        // (a station's logo with its label on this multiplex: an SId given to two
        // stations, KITE101! and MÖWE JAZZ, shows each its own)
        let ens_eid = ens.eid;
        let labels: Vec<Option<String>> = resolved
            .iter()
            .map(
                |(_, sid, _, is_ens, ..)| {
                    if *is_ens {
                        None
                    } else {
                        ens.services.get(sid).and_then(|s| s.label.as_ref()).map(|l| l.text.clone())
                    }
                },
            )
            .collect();
        for ((_, sid, ecc, ens, l, data), label) in resolved.iter().zip(&labels) {
            let issues = logo_issues(l, data);
            if let Some(h) = self.health.get_mut(&ueid) {
                for i in issues {
                    h.logos.note(i);
                }
            }
            changed |= self.put_logo(
                *sid,
                *ecc,
                *ens,
                l.width,
                l.height,
                data,
                "SPI",
                &l.url,
                label.as_deref(),
                if *ens { None } else { ens_eid },
            );
        }
        let done: Vec<usize> = resolved.iter().map(|r| r.0).collect();
        let mut i = 0;
        self.pending.retain(|_| {
            let keep = !done.contains(&i);
            i += 1;
            keep
        });
        changed
    }

    /// The service information `name` of a multiplex: the texts of its stations
    /// and the logos to wait for. Returns true when something changed.
    fn add_si(&mut self, ens: &Ensemble, ueid: u32, name: &str, doc: &spi::Element) -> bool {
        let mut changed = false;
        // the multiplex's own logos, kept by its EId (the interface shows them by the ensemble)
        for (ecc, eid, l) in spi::ensemble_logos(doc) {
            let id = eid as u32;
            if !self.pending.iter().any(|(ps, _, pens, pl)| *pens && *ps == id && *pl == l) {
                self.pending.push((id, ecc, true, l));
            }
        }
        // (each station with all its entries)
        let services = spi::services(doc);
        let mut stations: Vec<((u8, u32), Vec<&ServiceInfo>)> = Vec::new();
        for s in &services {
            for b in &s.bearers {
                // (a secondary component of the service, e.g. .1: not the station itself)
                let Some((ecc, _eid, sid, 0)) = spi::parse_bearer(b) else { continue };
                match stations.iter_mut().find(|(k, _)| *k == (ecc, sid)) {
                    Some((_, entries)) if entries.iter().any(|e| std::ptr::eq(*e, s)) => {}
                    Some((_, entries)) => entries.push(s),
                    None => stations.push(((ecc, sid), vec![s])),
                }
            }
        }
        let doc_key = format!("spi:{ueid:06X}:{name}");
        for ((ecc, sid), docs) in self.si_logos.iter_mut() {
            if !stations.iter().any(|(k, _)| *k == (*ecc, *sid)) {
                docs.remove(&doc_key);
            }
        }
        for ((ecc, sid), entries) in stations {
            let label = ens.services.get(&sid).and_then(|s| s.label.as_ref()).map(|l| l.text.as_str());
            let shared = entries.iter().any(|e| names_of(e) != names_of(entries[0]));
            let own = own_entries(entries, label);
            let unsure = shared && label.is_none();
            if unsure {
                self.si_unsure.insert((ecc, sid));
            } else {
                self.si_unsure.remove(&(ecc, sid));
                if shared && !self.si_shared.contains(&(ecc, sid)) {
                    self.si_shared.push((ecc, sid));
                }
            }
            let first = own[0];
            let text = ServiceText {
                short_name: first.short_name.clone(),
                medium_name: first.medium_name.clone(),
                long_name: first.long_name.clone(),
                description: first.description.clone(),
                links: first.links.clone(),
            };
            changed |= self.set_text(ecc, sid, text);
            if !unsure {
                self.si_seen.push((ecc, sid, crate::sichanges::fields_of(first)));
                if self.si_seen.len() > 500 {
                    self.si_seen.remove(0);
                }
            }
            let mut logos: Vec<LogoRef> = Vec::new();
            for l in own.iter().flat_map(|e| &e.logos) {
                if !logos.contains(l) {
                    logos.push(l.clone());
                }
            }
            for l in &logos {
                if !self.pending.iter().any(|(ps, _, pens, pl)| !*pens && *ps == sid && pl == l) {
                    self.pending.push((sid, ecc, false, l.clone()));
                }
            }
            let docs = self.si_logos.entry((ecc, sid)).or_default();
            docs.insert(doc_key.clone(), logos);
            let all: Vec<LogoRef> = docs.values().flatten().cloned().collect();
            changed |= self.drop_unlisted_logos(ecc, sid, &all);
        }
        changed
    }

    fn add_epg(&mut self, doc: &spi::Element, scope_hint: Option<&str>) -> bool {
        let before = self.index.epg.clone();
        add_programmes(&mut self.index.epg, doc, scope_hint, None, crate::servicelist::now());
        let changed = self.index.epg != before;
        if changed {
            self.index_changed();
        }
        changed
    }

    /// A PI document of one service from RadioDNS (a day of its schedule):
    /// kept apart from the programme guide received over the air.
    pub fn add_radiodns_epg(&mut self, sid: u32, xml: &str) -> bool {
        let Some(doc) = spi::parse_xml(xml).filter(|d| d.name == "epg") else { return false };
        let before = self.index.epg_radiodns.get(&format!("{sid:X}")).cloned();
        add_programmes(&mut self.index.epg_radiodns, &doc, None, Some(sid), crate::servicelist::now());
        let changed = self.index.epg_radiodns.get(&format!("{sid:X}")) != before.as_ref();
        if changed {
            self.index_changed();
        }
        changed
    }

    /// Remember a document (replacing an older version from the same place).
    pub fn add_doc(&mut self, source: &str, key: &str, kind: &str, url: &str, scope: &str, size: usize, xml: &str) {
        let id = doc_id(key);
        let hash = doc_id(xml);
        if let Some(d) = self.index.docs.iter_mut().find(|d| d.id == id && d.hash == hash) {
            // the same document again (carousel repetition)
            d.received = crate::servicelist::now();
            return;
        }
        let items = if kind == "epg" {
            xml.matches("<programme").count()
        } else {
            xml.matches("<service>").count() + xml.matches("<service ").count()
        };
        let dir = self.dir.parent().unwrap_or(&self.dir).join("spi");
        let _ = std::fs::create_dir_all(&dir);
        if std::fs::write(dir.join(format!("{id}.xml")), xml).is_err() {
            return;
        }
        self.index.docs.retain(|d| d.id != id);
        self.index.docs.push(SpiDoc {
            id,
            source: source.to_string(),
            kind: kind.to_string(),
            url: url.to_string(),
            scope: scope.to_string(),
            received: crate::servicelist::now(),
            size,
            items,
            hash,
        });
        if self.index.docs.len() > MAX_DOCS {
            // programme information is the most numerous: drop the oldest first
            self.index.docs.sort_by_key(|d| (d.kind != "epg", d.received));
            let old: Vec<SpiDoc> = self.index.docs.drain(..self.index.docs.len() - MAX_DOCS).collect();
            for d in old {
                let _ = std::fs::remove_file(dir.join(format!("{}.xml", d.id)));
            }
        }
        // (the one of the same multiplex from before its ECC was known)
        if let Some(added) = self.index.docs.last().cloned() {
            self.index.docs.retain(|d| {
                let old = without_ecc_of(d, &added);
                if old {
                    let _ = std::fs::remove_file(dir.join(format!("{}.xml", d.id)));
                }
                !old
            });
        }
        self.index.docs.sort_by_key(|d| std::cmp::Reverse(d.received));
        self.docs_dirty = true;
        self.index_changed();
        log::info!(
            "SPI document from {source}: {kind} ({items} {}), {} kB, {scope}",
            if kind == "epg" { "programmes" } else { "services" },
            size / 1024
        );
    }

    /// Documents of a multiplex its carousel no longer carries (renamed by the
    /// multiplexer, or gone): out of the list, not shown next to the new ones.
    /// Without a MOT directory to tell, only a second service information.
    fn forget_gone_docs(&mut self, ueid: u32, directory: &[String], kind: &str, name: &str) {
        let of_this = format!("({ueid:06X})");
        let dir = self.dir.parent().unwrap_or(&self.dir).join("spi");
        let mut gone_keys: Vec<String> = Vec::new();
        self.index.docs.retain(|d| {
            let gone = d.source == "SPI"
                && d.scope.ends_with(&of_this)
                && d.url != name
                && if directory.is_empty() { kind == "serviceInformation" && d.kind == kind } else { !directory.contains(&d.url) };
            if gone {
                let _ = std::fs::remove_file(dir.join(format!("{}.xml", d.id)));
                gone_keys.push(format!("spi:{ueid:06X}:{}", d.url));
            }
            !gone
        });
        if !gone_keys.is_empty() {
            // (what they listed holds no logo any more)
            for docs in self.si_logos.values_mut() {
                docs.retain(|k, _| !gone_keys.contains(k));
            }
            self.docs_dirty = true;
            self.index_changed();
        }
    }

    pub fn docs_json(&self) -> Value {
        // the diagnostics of each multiplex's carousel, the worst first
        let health: serde_json::Map<String, Value> = self
            .health
            .iter()
            .map(|(ueid, h)| {
                let mut all: Vec<&MotIssue> = h.signalling.iter().chain(&h.mot).chain(&h.document.0).chain(&h.logos.0).collect();
                all.sort_by_key(|i| std::cmp::Reverse(i.level));
                (format!("{ueid:06X}"), json!(all))
            })
            .collect();
        json!({"type": "spiDocs", "docs": self.index.docs, "health": health})
    }

    /// The packet component a MOT object (SPI, slideshow) came in, as FIG 0/3
    /// signals it. A DG flag of 1 says the component carries no MSC data groups,
    /// yet MOT travels in nothing else (EN 300 401 6.3.2, EN 301 234): receivers
    /// that believe the flag drop the whole service (a car radio showed no logo of
    /// a multiplex until the flag became 0, while this decoder, which ignores the
    /// flag, showed them all). An error, of each component apart (by its SCId).
    pub fn note_component(&mut self, ens: &Ensemble, sid: u32, scid: u16) {
        let Some(ueid) = ens.ueid() else { return };
        let issue = ens
            .services
            .get(&sid)
            .and_then(|s| s.components.iter().find(|c| c.scid == Some(scid)).map(|c| (s, c)))
            .filter(|(_, c)| c.tmid == 3 && c.packet_address.is_some() && !c.dg_flag)
            .map(|(s, _)| {
                let name = s.label.as_ref().map(|l| l.text.clone()).unwrap_or_else(|| format!("{sid:X}"));
                MotIssue::new(2, "dgFlag", name).text(scid.to_string())
            });
        let h = self.health.entry(ueid).or_default();
        let key = scid.to_string();
        let mut issues: Vec<MotIssue> = h.signalling.iter().filter(|i| i.text.as_deref() != Some(key.as_str())).cloned().collect();
        issues.extend(issue);
        if h.signalling != issues {
            h.signalling = issues;
            self.docs_dirty = true;
        }
    }

    /// What the MOT decoder noticed of the carousel (each object carries the
    /// state so far); a new directory starts the diagnostics anew.
    fn note_mot_issues(&mut self, ueid: u32, object: &MotObject) {
        let h = self.health.entry(ueid).or_default();
        if !Arc::ptr_eq(&h.directory, &object.directory_names) && !object.directory_names.is_empty() {
            h.directory = object.directory_names.clone();
            h.document = Issues::default();
            h.logos = Issues::default();
            self.docs_dirty = true;
        }
        if h.mot != object.issues {
            h.mot = object.issues.clone();
            self.docs_dirty = true;
        }
    }

    /// An SPI document: its encoding, and of an SI the names, the ensembles,
    /// the scope and the logos it names.
    fn note_document(&mut self, ueid: u32, object: &MotObject, doc: Option<&spi::Element>, problems: &[(u8, String)]) {
        let h = self.health.entry(ueid).or_default();
        let before = h.document.0.clone();
        let name = if object.content_name.is_empty() { format!("TID {}", object.transport_id) } else { object.content_name.clone() };
        for (level, p) in problems {
            h.document.note(MotIssue::new(*level, "encoding", name.clone()).text(p.clone()));
        }
        if doc.is_none() {
            h.document.note(MotIssue::new(2, "undecodable", name.clone()));
        }
        // the scope: another multiplex's documents in this one's carousel
        if let Some(s) = object.param(0x27).filter(|s| s.len() == 3) {
            let scope = ((s[0] as u32) << 16) | ((s[1] as u32) << 8) | s[2] as u32;
            if ueid != 0 && scope != ueid {
                h.document.note(MotIssue::new(0, "scope", name.clone()).text(format!("{scope:06X}")));
            }
        }
        if let Some(doc) = doc.filter(|d| d.name == "serviceInformation") {
            let mut ensembles = Vec::new();
            doc.find_all("ensemble", &mut ensembles);
            for e in ensembles {
                if e.child("shortName").is_none() || e.child("mediumName").is_none() {
                    h.document.note(MotIssue::new(1, "ensembleNames", e.attr("id").unwrap_or("").to_string()));
                }
            }
            for s in spi::services(doc) {
                let station = s.medium_name.clone().or(s.short_name.clone()).or(s.long_name.clone()).unwrap_or_default();
                for (field, value, limit) in
                    [("shortName", &s.short_name, 8usize), ("mediumName", &s.medium_name, 16), ("longName", &s.long_name, 128)]
                {
                    let n = value.as_deref().map_or(0, |v| v.trim().chars().count());
                    if n > limit {
                        h.document.note(MotIssue::new(1, "nameLength", station.clone()).ab(n as u64, limit as u64).text(field));
                    }
                }
                // a logo the SI names that the carousel does not carry
                if !object.directory_names.is_empty() {
                    for l in &s.logos {
                        let file = l.url.trim_start_matches('/');
                        if !object.directory_names.iter().any(|n| n == file || *n == l.url) {
                            h.document.note(MotIssue::new(1, "missingLogo", l.url.clone()));
                        }
                    }
                }
            }
        }
        if h.document.0 != before {
            self.docs_dirty = true;
        }
    }

    pub fn doc_json(&self, id: &str) -> Value {
        let dir = self.dir.parent().unwrap_or(&self.dir).join("spi");
        let ok = self.index.docs.iter().any(|d| d.id == id) && id.chars().all(|c| c.is_ascii_hexdigit());
        let xml = if ok { std::fs::read_to_string(dir.join(format!("{id}.xml"))).ok() } else { None };
        // (documents stored before control characters were left out of the XML)
        let xml = xml.map(|x| x.chars().filter(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r')).collect::<String>());
        json!({"type": "spiDoc", "id": id, "xml": xml})
    }

    /// The services with a programme guide and the number of its programmes:
    /// received over the air (`services`) and from RadioDNS (`radiodns`).
    pub fn epg_index_json(&self) -> Value {
        let count = |epg: &HashMap<String, Vec<Programme>>| -> HashMap<String, usize> {
            epg.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| (k.clone(), v.len())).collect()
        };
        json!({"type": "epgIndex", "services": count(&self.index.epg), "radiodns": count(&self.index.epg_radiodns)})
    }

    pub fn epg_json(&self, sid: u32) -> Value {
        let key = format!("{sid:X}");
        json!({
            "type": "epg",
            "sid": sid,
            "programmes": self.index.epg.get(&key).cloned().unwrap_or_default(),
            "radiodns": self.index.epg_radiodns.get(&key).cloned().unwrap_or_default(),
        })
    }

    /// Largest logo of a service (file name, mime) for link previews and the
    /// car's lists: a square one first, else another (Polskie Radio sends only
    /// 100x70 ones, which left its stations without a logo in the car).
    /// `label`, `eid`: the station's and its multiplex's, for an SId given to
    /// two stations (`conflict`, see for_station).
    pub fn best_logo(&self, sid: u32, ecc: u8, label: Option<&str>, eid: Option<u16>, conflict: bool) -> Option<(String, String)> {
        let list: Vec<&LogoVariant> = self
            .index
            .logos
            .iter()
            .filter(|v| v.sid == sid && !v.ensemble && (v.ecc == ecc || v.ecc == 0 || ecc == 0) && is_picture_mime(&v.mime))
            .collect();
        for_station(list, label, eid, conflict)
            .into_iter()
            .max_by_key(|v| (v.width == v.height, v.width.min(600), v.source == "SPI"))
            .map(|v| (v.file.clone(), v.mime.clone()))
    }

    /// The logos of a service received over the air (SPI), for the server map.
    pub fn spi_logos(&self, ecc: u8, sid: u32) -> Vec<&LogoVariant> {
        self.index.logos.iter().filter(|v| v.sid == sid && !v.ensemble && v.source == "SPI" && (v.ecc == ecc || v.ecc == 0)).collect()
    }

    /// A multiplex's own logos (SPI), for the server map.
    pub fn ensemble_logos(&self, ecc: u8, eid: u16) -> Vec<&LogoVariant> {
        self.index.logos.iter().filter(|v| v.ensemble && v.sid == eid as u32 && (v.ecc == ecc || v.ecc == 0)).collect()
    }

    pub fn logo_path(&self, v: &LogoVariant) -> PathBuf {
        self.dir.join(&v.file)
    }

    /// A file of the store by its name (best_logo).
    pub fn file_path(&self, file: &str) -> PathBuf {
        self.dir.join(file)
    }

    pub fn text(&self, ecc: u8, sid: u32) -> Option<&ServiceText> {
        self.index.texts.get(&format!("{ecc:02x}{sid:04x}"))
    }

    /// The programme guide of a service received over the air (kept by SId:
    /// see add_epg), not the one from RadioDNS.
    pub fn programmes(&self, sid: u32) -> &[Programme] {
        self.index.epg.get(&format!("{sid:X}")).map(|v| v.as_slice()).unwrap_or(&[])
    }

    pub fn has_radiodns_logos(&self, sid: u32, ecc: u8) -> bool {
        self.index.logos.iter().any(|v| v.sid == sid && v.ecc == ecc && v.source == "RadioDNS")
    }

    /// The logos of the stations `wanted` (those a listener can see: the
    /// ones received here; a RadioDNS document names a thousand others), and
    /// all the ones received over the air: an SI document lists stations of
    /// other multiplexes too, and the SPI view shows their logos (04.12: a
    /// logo of the carousel shown as not in the cache).
    pub fn list_json(&self, wanted: &std::collections::HashSet<u32>) -> Value {
        let mut by: HashMap<String, Vec<&LogoVariant>> = HashMap::new();
        for v in self.index.logos.iter().filter(|v| wanted.contains(&v.sid) || v.source == "SPI") {
            // (a multiplex's own under "ens:" and its EId: never a station's)
            by.entry(if v.ensemble { format!("ens:{:X}", v.sid) } else { format!("{:X}", v.sid) }).or_default().push(v);
        }
        for v in by.values_mut() {
            v.sort_by_key(|x| (x.width as u32) * (x.height as u32));
        }
        json!({"type": "logos", "logos": by, "texts": self.index.texts})
    }

    pub fn get(&self, id: &str) -> Option<(Value, Vec<u8>)> {
        let v = self.index.logos.iter().find(|v| v.id == id)?;
        let data = std::fs::read(self.dir.join(&v.file)).ok()?;
        Some((json!({"kind": "logo", "id": v.id, "sid": v.sid, "mime": v.mime}), data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn logo_ref(url: &str) -> LogoRef {
        LogoRef { url: url.into(), mime: Some("image/png".into()), width: 128, height: 128, kind: None }
    }

    #[test]
    fn a_new_logo_replaces_the_old_and_one_no_longer_sent_is_gone() {
        let dir = std::env::temp_dir().join(format!("magicdab-spi-{}", std::process::id()));
        let mut s = SpiStore::load(&dir);
        let add = |s: &mut SpiStore, data: &[u8], url: &str| s.add_logo(0x1234, 0xE1, 128, 128, data, "SPI", url);
        let (old, new) = (png(128, 128, 8, 2, 0), png(128, 128, 8, 3, 0));
        assert!(add(&mut s, &old, "/logo128.png"));
        assert!(!add(&mut s, &old, "/logo128.png"));
        // (the same name and size, another picture)
        assert!(add(&mut s, &new, "/logo128.png"));
        let v = s.index.logos.iter().find(|v| v.sid == 0x1234).unwrap();
        assert_eq!(std::fs::read(s.logo_path(v)).unwrap(), new);
        let file = s.logo_path(v);
        assert!(!s.drop_unlisted_logos(0xE1, 0x1234, &[logo_ref("/logo128.png")]));
        // (the same file named without the path: the same logo)
        assert!(!s.drop_unlisted_logos(0xE1, 0x1234, &[logo_ref("logo128.png")]));
        assert!(s.drop_unlisted_logos(0xE1, 0x1234, &[logo_ref("/logo600.png")]));
        assert!(s.index.logos.is_empty() && !file.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A multiplex with stations of these labels, and a picture of its carousel.
    fn mux(eid: u16, stations: &[(u32, Option<&str>)]) -> Ensemble {
        use magicdab_dab::ensemble::{Label, Service};
        let mut ens = Ensemble { eid: Some(eid), ecc: Some(0xE1), ..Default::default() };
        for &(sid, label) in stations {
            ens.services.insert(sid, Service { sid, label: label.map(|l| Label::new(l.into(), 0)), ..Default::default() });
        }
        ens
    }

    fn picture(name: &str, body: Vec<u8>) -> MotObject {
        MotObject {
            transport_id: 1,
            content_type: 2,
            content_subtype: 3,
            content_name: name.into(),
            mime: None,
            params: Vec::new(),
            body_size: body.len(),
            took: std::time::Duration::ZERO,
            body,
            issues: Vec::new(),
            directory_names: Arc::new(Vec::new()),
        }
    }

    fn si(entries: &[(&str, &str)]) -> spi::Element {
        let services: String = entries
            .iter()
            .map(|(name, logo)| {
                format!(
                    "<service><mediumName>{name}</mediumName><mediaDescription><multimedia type=\"logo_unrestricted\" \
                     mimeValue=\"image/png\" url=\"{logo}\" width=\"100\" height=\"70\"/></mediaDescription>\
                     <bearer id=\"dab:1e1.1234.1a2b.0\"/></service>"
                )
            })
            .collect();
        spi::parse_xml(&format!("<serviceInformation><services>{services}</services></serviceInformation>")).unwrap()
    }

    #[test]
    fn an_sid_the_si_gives_to_two_stations_shows_the_one_on_the_multiplex() {
        let dir = std::env::temp_dir().join(format!("magicdab-spi-shared-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = SpiStore::load(&dir);
        let doc = si(&[("Kite News", "/news.png"), ("Oxbow", "/oxbow.png")]);
        let (news, oxbow) = (picture("news.png", png(100, 70, 8, 2, 0)), picture("oxbow.png", png(100, 70, 8, 3, 0)));
        let shown = |s: &SpiStore| s.index.logos.iter().map(|v| v.url.clone()).collect::<Vec<_>>();
        // the label not received yet: the first one, nothing for the change log
        let ens = mux(0x1234, &[(0x1A2B, None)]);
        s.add_si(&ens, 0xE11234, "SI", &doc);
        s.on_object(&ens, &news);
        s.on_object(&ens, &oxbow);
        assert_eq!(shown(&s), ["/news.png"]);
        assert!(s.si_seen.is_empty() && s.logo_seen.is_empty() && s.si_shared.is_empty());
        // the label known: its own, and it stays however often both come
        let ens = mux(0x1234, &[(0x1A2B, Some("OXBOW"))]);
        assert!(s.add_si(&ens, 0xE11234, "SI", &doc));
        s.on_object(&ens, &oxbow);
        assert_eq!(shown(&s), ["/oxbow.png"]);
        for _ in 0..3 {
            assert!(!s.add_si(&ens, 0xE11234, "SI", &doc));
            assert!(!s.on_object(&ens, &news));
            assert!(!s.on_object(&ens, &oxbow));
        }
        assert_eq!(shown(&s), ["/oxbow.png"]);
        assert_eq!(s.service_name(0xE1, 0x1A2B).as_deref(), Some("Oxbow"));
        assert_eq!(s.si_shared, [(0xE1, 0x1A2B)]);
        assert!(s.si_seen.iter().all(|(_, _, f)| f.contains(&("siMediumName", "Oxbow".to_string()))));
        assert!(!s.logo_seen.is_empty() && s.logo_seen.iter().all(|l| l.3 == s.logo_seen[0].3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_logos_of_one_size_do_not_take_turns() {
        let dir = std::env::temp_dir().join(format!("magicdab-spi-turns-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = SpiStore::load(&dir);
        let ens = mux(0x1234, &[(0x1A2B, Some("Oxbow"))]);
        let (a, b) = (picture("a.png", png(100, 70, 8, 2, 0)), picture("b.png", png(100, 70, 8, 3, 0)));
        let both = si(&[("Oxbow", "/a.png"), ("Oxbow", "/b.png")]);
        s.add_si(&ens, 0xE11234, "SI", &both);
        s.on_object(&ens, &a);
        assert!(!s.on_object(&ens, &b));
        assert!(!s.add_si(&ens, 0xE11234, "SI", &both) && !s.on_object(&ens, &b));
        assert_eq!(s.index.logos[0].url, "/a.png");
        // the one kept no longer listed: the other one, also from a document of a new name
        s.add_doc("SPI", "spi:E11234:SI", "serviceInformation", "SI", "Mux (E11234)", 1, "<serviceInformation/>");
        s.forget_gone_docs(0xE11234, &["SI2".into()], "serviceInformation", "SI2");
        s.add_si(&ens, 0xE11234, "SI2", &si(&[("Oxbow", "/b.png")]));
        assert!(s.on_object(&ens, &b));
        assert_eq!(s.index.logos.iter().map(|v| v.url.as_str()).collect::<Vec<_>>(), ["/b.png"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A binary service information with nothing in it, as a MOT object.
    fn empty_si(name: &str) -> MotObject {
        MotObject { content_type: 7, body: vec![0x03, 0x00], body_size: 2, ..picture(name, Vec::new()) }
    }

    #[test]
    fn a_document_waits_for_the_country_of_its_multiplex() {
        let dir = std::env::temp_dir().join(format!("magicdab-spi-ecc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = SpiStore::load(&dir);
        let scopes = |s: &SpiStore| s.index.docs.iter().map(|d| d.scope.clone()).collect::<Vec<_>>();
        let known = mux(0x1234, &[]);
        let early = Ensemble { ecc: None, ..known.clone() };
        // no multiplex (the channel just changed): nothing kept
        s.on_object(&Ensemble::default(), &empty_si("SI"));
        assert!(scopes(&s).is_empty() && s.waiting.is_empty());
        // the ECC not received yet: once, under the whole number
        s.on_object(&early, &empty_si("SI"));
        s.on_object(&early, &empty_si("SI"));
        s.on_ensemble(&early, false);
        assert!(scopes(&s).is_empty() && s.waiting.len() == 1);
        s.on_ensemble(&known, false);
        assert_eq!(scopes(&s), [" (E11234)"]);
        assert!(s.waiting.is_empty());
        // what an earlier visit left waiting is not taken for the new one's
        s.on_object(&early, &empty_si("SI"));
        s.on_ensemble(&early, true);
        assert!(s.waiting.is_empty());
        // a multiplex that sends no ECC gives its documents all the same
        let other = Ensemble { eid: Some(0x5678), ..early.clone() };
        s.on_object(&other, &empty_si("SI"));
        s.waiting[0].1 = std::time::Instant::now().checked_sub(ECC_WAIT).unwrap();
        s.on_object(&other, &empty_si("SI"));
        assert_eq!(scopes(&s).iter().filter(|x| x.ends_with("(005678)")).count(), 1);
        // and once it does, they are there with it alone
        s.on_object(&mux(0x5678, &[]), &empty_si("SI"));
        let mut all = scopes(&s);
        all.sort();
        assert_eq!(all, [" (E11234)", " (E15678)"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn documents_kept_twice_are_there_once_after_a_start() {
        let dir = std::env::temp_dir().join(format!("magicdab-spi-twice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = SpiStore::load(&dir);
        let id = |ueid: u32| doc_id(&format!("spi:{ueid:06X}:SI"));
        for ueid in [0xE11234, 0, 0x5678, 0x1234] {
            // (written past add_doc, which leaves no such pair)
            s.index.docs.push(SpiDoc {
                id: id(ueid),
                source: "SPI".into(),
                kind: "serviceInformation".into(),
                url: "SI".into(),
                scope: format!("Mux ({ueid:06X})"),
                received: 1,
                size: 1,
                items: 0,
                hash: String::new(),
            });
            std::fs::create_dir_all(dir.join("spi")).unwrap();
            std::fs::write(dir.join("spi").join(format!("{}.xml", id(ueid))), "<serviceInformation/>").unwrap();
        }
        s.save();
        let s = SpiStore::load(&dir);
        assert_eq!(s.index.docs.iter().map(|d| d.scope.as_str()).collect::<Vec<_>>(), ["Mux (E11234)", "Mux (005678)"]);
        assert_eq!(std::fs::read_dir(dir.join("spi")).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn documents_no_longer_in_the_carousel_are_gone() {
        let dir = std::env::temp_dir().join(format!("magicdab-spi-docs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = SpiStore::load(&dir);
        let si = "<serviceInformation><service></service></serviceInformation>";
        let add = |s: &mut SpiStore, ueid: u32, kind: &str, name: &str, xml: &str| {
            s.add_doc("SPI", &format!("spi:{ueid:06X}:{name}"), kind, name, &format!("Mux ({ueid:06X})"), xml.len(), xml)
        };
        add(&mut s, 0xE01234, "serviceInformation", "SI", si);
        add(&mut s, 0xE01234, "epg", "20261130_PI.xml", "<epg/>");
        add(&mut s, 0xE05678, "serviceInformation", "SI", si);
        let names = |s: &SpiStore| {
            let mut v: Vec<String> = s.index.docs.iter().map(|d| format!("{}:{}", &d.scope[5..11], d.url)).collect();
            v.sort();
            v
        };
        // the multiplexer renamed its service information and dropped yesterday's guide
        s.forget_gone_docs(0xE01234, &["SI.xml".into(), "logo.png".into()], "serviceInformation", "SI.xml");
        add(&mut s, 0xE01234, "serviceInformation", "SI.xml", si);
        assert_eq!(names(&s), ["E01234:SI.xml", "E05678:SI"]);
        // no directory: a second service information goes, a guide stays
        add(&mut s, 0xE05678, "epg", "PI", "<epg/>");
        s.forget_gone_docs(0xE05678, &[], "serviceInformation", "transport 7");
        assert_eq!(names(&s), ["E01234:SI.xml", "E05678:PI"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_carousel_signalled_without_data_groups_is_flagged() {
        use magicdab_dab::ensemble::{Component, Label, Service};
        let dir = std::env::temp_dir().join(format!("magicdab-spi-dg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = SpiStore::load(&dir);
        let component = |dg_flag: bool| Component {
            tmid: 3,
            ctype: 60,
            subch_id: Some(6),
            scid: Some(12),
            scids: Some(0),
            primary: true,
            ca: false,
            label: None,
            language: None,
            user_apps: Vec::new(),
            packet_address: Some(1),
            dg_flag,
        };
        let mut ens = Ensemble { eid: Some(0x1234), ecc: Some(0xE1), ..Default::default() };
        let service = Service { sid: 0xE1D234FE, is_data: true, label: Some(Label::new("Data".into(), 0)), ..Default::default() };
        ens.services.insert(0xE1D234FE, Service { components: vec![component(false)], ..service.clone() });
        let issues = |s: &SpiStore| s.docs_json()["health"]["E11234"].as_array().map(|a| a.len()).unwrap_or(0);
        s.note_component(&ens, 0xE1D234FE, 12);
        assert_eq!(s.docs_json()["health"]["E11234"][0]["code"], "dgFlag");
        assert_eq!(s.docs_json()["health"]["E11234"][0]["text"], "12");
        assert_eq!(s.docs_json()["health"]["E11234"][0]["level"], 2);
        // the multiplexer set the flag right (data groups used)
        ens.services.insert(0xE1D234FE, Service { components: vec![component(true)], ..service });
        s.note_component(&ens, 0xE1D234FE, 12);
        assert_eq!(issues(&s), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_multiplex_logo_is_not_the_logo_of_a_station_of_the_same_number() {
        // London S (EId C225) and BBC Radio 5 Live (SId C225), both E1 (issue #18)
        let dir = std::env::temp_dir().join(format!("magicdab-spi-ens-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = SpiStore::load(&dir);
        let (station, mux) = (png(128, 128, 8, 2, 0), png(128, 128, 8, 3, 0));
        assert!(s.add_logo(0xC225, 0xE1, 128, 128, &station, "SPI", "/5live128.png"));
        assert!(s.add_ensemble_logo(0xC225, 0xE1, 128, 128, &mux, "/mux128.png"));
        assert_eq!(s.index.logos.len(), 2);
        assert_eq!(std::fs::read(s.file_path(&s.best_logo(0xC225, 0xE1, None, None, false).unwrap().0)).unwrap(), station);
        assert_eq!(s.spi_logos(0xE1, 0xC225).len(), 1);
        assert_eq!(std::fs::read(s.logo_path(s.ensemble_logos(0xE1, 0xC225)[0])).unwrap(), mux);
        let list = s.list_json(&[0xC225].into_iter().collect());
        assert_eq!((list["logos"]["C225"].as_array().unwrap().len(), list["logos"]["ens:C225"][0]["ensemble"].as_bool()), (1, Some(true)));
        assert!(list["logos"]["C225"][0].get("ensemble").is_none());
        // the station's SPI listing it no more leaves the multiplex's alone
        assert!(s.drop_unlisted_logos(0xE1, 0xC225, &[]));
        assert_eq!(s.index.logos.iter().map(|v| v.ensemble).collect::<Vec<_>>(), [true]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_station_with_only_a_wide_logo_has_it_for_the_car() {
        let dir = std::env::temp_dir().join(format!("magicdab-spi-wide-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = SpiStore::load(&dir);
        assert!(s.add_logo(0x4321, 0xE1, 100, 70, &png(100, 70, 8, 2, 0), "SPI", "wide"));
        let wide = s.best_logo(0x4321, 0xE1, None, None, false).expect("the wide one when there is no square one").0;
        assert!(wide.contains("100x70"), "{wide}");
        // a square one comes first
        assert!(s.add_logo(0x4321, 0xE1, 32, 32, &png(32, 32, 8, 2, 0), "SPI", "square"));
        assert!(s.best_logo(0x4321, 0xE1, None, None, false).unwrap().0.contains("32x32"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_sid_given_to_two_stations_each_gets_its_own_logo() {
        let dir = std::env::temp_dir().join(format!("magicdab-spi-label-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = SpiStore::load(&dir);
        // (KITE101! and MÖWE JAZZ: both C5A7 with ECC E1)
        let (mux_a, mux_b, mux_c) = (Some(0xC7A1), Some(0xC7B2), Some(0xC7C3));
        assert!(s.add_radiodns_logo(
            0xC5A7,
            0xE1,
            Some("KITE101!"),
            mux_a,
            128,
            128,
            &png(128, 128, 8, 2, 0),
            "http://logos.example.org/kite101"
        ));
        // no conflict known: every logo of the SId, whatever the name (SPI may
        // call "XR24" "Example Radio 24")
        assert!(s.best_logo(0xC5A7, 0xE1, Some("MÖWE JAZZ"), mux_b, false).is_some());
        // a conflict: the multiplex's own, else the name nearest the label
        assert!(s.best_logo(0xC5A7, 0xE1, Some("KITE101!"), mux_a, true).is_some());
        assert!(s.best_logo(0xC5A7, 0xE1, Some("Kite 101"), mux_c, true).is_some());
        assert!(s.best_logo(0xC5A7, 0xE1, Some("MÖWE JAZZ"), mux_b, true).is_none());
        assert!(s.best_logo(0xC5A7, 0xE1, None, None, true).is_none());
        // MÖWE JAZZ's own logo of the same size: both kept, each to its station
        assert!(s.add_radiodns_logo(
            0xC5A7,
            0xE1,
            Some("MÖWE JAZZ"),
            mux_b,
            128,
            128,
            &png(128, 128, 8, 2, 1),
            "http://logos.example.org/moewe"
        ));
        let of = |s: &SpiStore, label, eid| s.best_logo(0xC5A7, 0xE1, Some(label), eid, true).map(|l| l.0);
        assert_ne!(of(&s, "MÖWE JAZZ", mux_b), of(&s, "KITE101!", mux_a));
        assert_eq!(of(&s, "MÖWE JAZZ", mux_c), of(&s, "MÖWE JAZZ", mux_b));
        // (kept over a restart)
        s.save();
        let s = SpiStore::load(&dir);
        assert!(of(&s, "MÖWE JAZZ", mux_b).is_some_and(|f| f.ends_with("-c7b2.png")), "{:?}", of(&s, "MÖWE JAZZ", mux_b));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_pictures_are_kept_as_logos() {
        let dir = std::env::temp_dir().join(format!("magicdab-spi-kinds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = SpiStore::load(&dir);
        let add = |s: &mut SpiStore, data: &[u8]| s.add_logo(0x4321, 0xE1, 128, 128, data, "RadioDNS", "http://logos.example.org/a");
        // a document with a script, a page, the answer of some other server
        for other in [
            &b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>"[..],
            b"<?xml version=\"1.0\"?><svg/>",
            b"<!doctype html><script>1</script>",
            b"{\"secret\": 1}",
            b"",
        ] {
            assert!(!add(&mut s, other), "{other:?}");
        }
        assert!(s.index.logos.is_empty());
        assert_eq!(sniff_mime(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"), "application/octet-stream");
        assert!(add(&mut s, &png(128, 128, 8, 2, 0)));
        assert_eq!(s.index.logos[0].mime, "image/png");
        assert_eq!(s.best_logo(0x4321, 0xE1, None, None, false).map(|l| l.1).as_deref(), Some("image/png"));
        // an index of a version that kept the type the broadcaster named
        s.index.logos.push(LogoVariant {
            id: "e14321-128x128-spi".into(),
            file: "e14321-128x128-spi.svg".into(),
            mime: "image/svg+xml".into(),
            ..s.index.logos[0].clone()
        });
        s.index.logos.push(LogoVariant {
            id: "e14321-64x64-spi".into(),
            file: "e14321-64x64-spi.bin".into(),
            mime: "image/svg+xml;charset=utf-8".into(),
            ..s.index.logos[0].clone()
        });
        std::fs::write(dir.join("logos").join("e14321-128x128-spi.svg"), b"<svg/>").unwrap();
        // (a picture kept under another name of its type stays, as what it is)
        s.index.logos.push(LogoVariant {
            id: "e14321-32x32-spi".into(),
            file: "e14321-32x32-spi.jpg".into(),
            mime: "image/jpg".into(),
            ..s.index.logos[0].clone()
        });
        std::fs::write(dir.join("logos").join("e14321-32x32-spi.jpg"), b"\xFF\xD8\xFF\xE0rest").unwrap();
        s.save();
        let s = SpiStore::load(&dir);
        assert_eq!(s.index.logos.iter().map(|v| v.mime.as_str()).collect::<Vec<_>>(), ["image/png", "image/jpeg"]);
        assert!(!dir.join("logos").join("e14321-128x128-spi.svg").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The start of a PNG: signature and IHDR (width, height, depth, colour, interlace).
    fn png(w: u32, h: u32, depth: u8, colour: u8, interlace: u8) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&[depth, colour, 0, 0, interlace]);
        v
    }

    #[test]
    fn logos_against_what_the_si_says_of_them() {
        let codes = |l: &LogoRef, data: &[u8]| logo_issues(l, data).iter().map(|i| i.code).collect::<Vec<_>>();
        let unrestricted = LogoRef {
            url: "/a.png".into(),
            mime: Some("image/png".into()),
            width: 112,
            height: 32,
            kind: Some("logo_unrestricted".into()),
        };
        assert!(codes(&unrestricted, &png(112, 32, 8, 3, 0)).is_empty());
        assert_eq!(codes(&unrestricted, &png(120, 32, 8, 2, 1)), ["logoSize", "pngInterlace"]);
        let mut icc = png(112, 32, 16, 6, 0);
        icc.extend_from_slice(b"\0\0\0\x10iCCP");
        assert_eq!(codes(&unrestricted, &icc), ["png16", "pngAlpha", "pngIccp"]);
        // a JPEG said to be a PNG
        assert_eq!(codes(&unrestricted, b"\xFF\xD8\xFF\xE0rest"), ["notPng"]);
        // a legacy logo of more than 5 kB
        let mut big = png(32, 32, 8, 2, 0);
        big.resize(6000, 0);
        let square = LogoRef { width: 32, height: 32, kind: Some("logo_colour_square".into()), ..unrestricted };
        assert_eq!(codes(&square, &big), ["logoBytes"]);
    }

    #[test]
    fn iso_times() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso("2026-08-21T15:51:00+02:00"), Some(1787320260));
        assert_eq!(parse_duration("PT1H30M"), Some(5400));
        assert_eq!(parse_duration("PT3600S"), Some(3600));
    }

    #[test]
    fn programme_guide_from_radiodns_kept_apart() {
        let dir = std::env::temp_dir().join(format!("magicdab-spi-rdns-{}", std::process::id()));
        let mut s = SpiStore::load(&dir);
        let now = crate::servicelist::now();
        let at = |h: i64| chrono::DateTime::from_timestamp(now - now % 3600 + h * 3600, 0).unwrap().to_rfc3339();
        let pi = |items: &[(i64, &str)]| {
            let mut x = String::from(r#"<?xml version="1.0"?><epg xmlns="http://www.worlddab.org/schemas/spi/31"><schedule>"#);
            for (h, name) in items {
                x += &format!(
                    r#"<programme><mediumName>{name}</mediumName><location><time time="{}" duration="PT1H"/><bearer id="fm:de.1234.09580"/></location></programme>"#,
                    at(*h)
                );
            }
            x + "</schedule></epg>"
        };
        // every programme under the SId asked for, whatever its bearers say
        assert!(s.add_radiodns_epg(0x1234, &pi(&[(0, "Morning"), (1, "Noon"), (2, "Evening")])));
        assert!(!s.add_radiodns_epg(0x1234, &pi(&[(0, "Morning"), (1, "Noon"), (2, "Evening")])));
        let v = s.epg_json(0x1234);
        assert_eq!(v["programmes"].as_array().map(Vec::len), Some(0));
        assert_eq!(v["radiodns"].as_array().map(Vec::len), Some(3));
        assert_eq!(s.epg_index_json()["radiodns"]["1234"], 3);
        assert!(s.epg_index_json()["services"].as_object().is_some_and(|o| o.is_empty()));
        // the map gets what came over the air only
        assert!(s.programmes(0x1234).is_empty());
        // a new version of the day: what it no longer lists is gone
        assert!(s.add_radiodns_epg(0x1234, &pi(&[(0, "Morning"), (2, "Late")])));
        let names: Vec<String> =
            s.epg_json(0x1234)["radiodns"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap().to_string()).collect();
        assert_eq!(names, ["Morning", "Late"]);
        // not a programme guide
        assert!(!s.add_radiodns_epg(0x1234, "<html><body>Not found</body></html>"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
