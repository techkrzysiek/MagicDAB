//! Complete passes of the MOT directory carousels received (dab carousel.rs),
//! for anyone let in to download: the packets as they came (.bin) and the
//! objects of the pass (.zip), a few an hour per address.

use magicdab_dab::carousel::CarouselPass;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Passes kept: the newest of each carousel, of this many carousels.
const KEEP: usize = 24;
/// Downloads an hour per address (an IPv6 /64 counts as one), at once per
/// address, and at once in all (they go through the receiver's uplink).
const PER_HOUR: usize = 20;
const PER_ADDRESS: usize = 2;
const AT_ONCE: usize = 4;

pub struct Stored {
    pub channel: String,
    pub sid: u32,
    pub scid: u16,
    pub pass: Arc<CarouselPass>,
    /// When it was complete (Unix time) and its local time for the ZIP entries.
    pub unix: i64,
    dos: (u16, u16),
}

static PASSES: Mutex<VecDeque<Arc<Stored>>> = Mutex::new(VecDeque::new());

/// A complete pass of the carousel of a service component, received on `channel`.
pub fn store(channel: &str, sid: u32, scid: u16, ua_type: u16, pass: Arc<CarouselPass>) {
    use chrono::{Datelike, Timelike};
    let now = chrono::Local::now();
    let dos_time = ((now.hour() as u16) << 11) | ((now.minute() as u16) << 5) | (now.second() as u16 / 2);
    let dos_date = (((now.year() - 1980).clamp(0, 127) as u16) << 9) | ((now.month() as u16) << 5) | now.day() as u16;
    log::debug!(
        "carousel {channel} {sid:X}/{scid} (UA {ua_type:#05x}): a complete pass, {} packets, {} kB, {} objects, {:.0} s",
        pass.packet_count,
        pass.packets.len() / 1024,
        pass.objects.len(),
        pass.seconds
    );
    let s = Arc::new(Stored { channel: channel.to_string(), sid, scid, pass, unix: now.timestamp(), dos: (dos_time, dos_date) });
    let mut p = PASSES.lock();
    p.retain(|o| !(o.channel == channel && o.sid == sid && o.scid == scid));
    p.push_back(s);
    while p.len() > KEEP {
        p.pop_front();
    }
}

pub fn get(channel: &str, sid: u32, scid: u16) -> Option<Arc<Stored>> {
    PASSES.lock().iter().find(|o| o.channel == channel && o.sid == sid && o.scid == scid).cloned()
}

/// The pass of a carousel: of `channel` if there is one, else the newest of another channel.
pub fn find(sid: u32, scid: u16, channel: Option<&str>) -> Option<Arc<Stored>> {
    let p = PASSES.lock();
    let mut mine = p.iter().filter(|o| o.sid == sid && o.scid == scid);
    channel.and_then(|c| mine.clone().find(|o| o.channel == c)).or_else(|| mine.next_back()).cloned()
}

/// What the carousel list tells of the pass at hand (null: none yet).
pub fn info(channel: Option<&str>, sid: u32, scid: u16) -> Value {
    match channel.and_then(|c| get(c, sid, scid)) {
        Some(s) => json!({
            "bytes": s.pass.packets.len(),
            "packets": s.pass.packet_count,
            "objects": s.pass.objects.len(),
            "seconds": s.pass.seconds.round(),
            "at": s.unix,
        }),
        None => Value::Null,
    }
}

/// The name of its download: `12C-1234-1.bin` (channel, SId, SCId).
pub fn file_name(s: &Stored, zip: bool) -> String {
    format!("{}-{:X}-{}.{}", s.channel, s.sid, s.scid, if zip { "zip" } else { "bin" })
}

/// (channel, SId, SCId, ZIP) of a download name.
pub fn parse_name(name: &str) -> Option<(String, u32, u16, bool)> {
    let (stem, ext) = name.rsplit_once('.')?;
    let zip = match ext {
        "zip" => true,
        "bin" => false,
        _ => return None,
    };
    let mut parts = stem.split('-');
    let (channel, sid, scid) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || channel.is_empty() || channel.len() > 4 || !channel.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    if sid.is_empty() || sid.len() > 8 {
        return None;
    }
    Some((channel.to_string(), u32::from_str_radix(sid, 16).ok()?, scid.parse().ok()?, zip))
}

/// The objects of the pass in a ZIP archive (stored, not compressed: the
/// pictures would not get smaller), under their MOT content names.
pub fn zip(s: &Stored) -> Vec<u8> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let entries: Vec<(String, &[u8])> = s
        .pass
        .objects
        .iter()
        .map(|o| {
            let mut name = entry_name(&o.content_name).unwrap_or_else(|| format!("TID{}", o.transport_id));
            let n = seen.entry(name.clone()).or_insert(0);
            *n += 1;
            if *n > 1 {
                name = match name.rsplit_once('.') {
                    Some((a, b)) if !a.is_empty() && !b.contains('/') => format!("{a}~{n}.{b}"),
                    _ => format!("{name}~{n}"),
                };
            }
            (name, o.body.as_slice())
        })
        .collect();
    zip_stored(&entries, s.dos)
}

/// A content name as a path inside the archive: no absolute paths, no `..`,
/// no characters file systems refuse.
fn entry_name(name: &str) -> Option<String> {
    let parts: Vec<String> = name
        .replace('\\', "/")
        .split('/')
        .filter(|p| !p.is_empty() && *p != "." && *p != "..")
        .map(|p| p.chars().filter(|c| !c.is_control() && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|')).collect::<String>())
        .filter(|p| !p.trim().is_empty() && !p.trim_matches('.').is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn zip_stored(entries: &[(String, &[u8])], (time, date): (u16, u16)) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.iter().map(|e| e.1.len() + e.0.len() + 100).sum::<usize>() + 22);
    let mut central = Vec::new();
    for (name, data) in entries {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        let crc = crc.sum();
        let offset = out.len() as u32;
        let common = |v: &mut Vec<u8>| {
            v.extend_from_slice(&20u16.to_le_bytes()); // version needed
            v.extend_from_slice(&0x0800u16.to_le_bytes()); // names in UTF-8
            v.extend_from_slice(&0u16.to_le_bytes()); // stored
            v.extend_from_slice(&time.to_le_bytes());
            v.extend_from_slice(&date.to_le_bytes());
            v.extend_from_slice(&crc.to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(name.len() as u16).to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes()); // no extra field
        };
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        common(&mut out);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // made by
        common(&mut central);
        central.extend_from_slice(&[0; 6]); // comment length, disk, internal attributes
        central.extend_from_slice(&0u32.to_le_bytes()); // external attributes
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]); // disk numbers
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[derive(Default)]
struct Downloads {
    started: HashMap<String, VecDeque<Instant>>,
    active: HashMap<String, usize>,
}

static DOWNLOADS: Mutex<Option<Downloads>> = Mutex::new(None);

/// A download in progress: its place is free again when it is dropped.
pub struct Slot {
    key: String,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut d = DOWNLOADS.lock();
        if let Some(n) = d.get_or_insert_with(Downloads::default).active.get_mut(&self.key) {
            *n = n.saturating_sub(1);
        }
    }
}

/// The address a limit counts: an IPv6 address by its /64 (one connection
/// has a whole network of them).
fn limit_key(ip: &str) -> String {
    match ip.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) if v6.to_ipv4_mapped().is_none() => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        _ => ip.to_string(),
    }
}

/// A place for a download to `ip`, or how long to wait for one.
pub fn slot(ip: &str) -> Result<Slot, Duration> {
    let key = limit_key(ip);
    let hour = Duration::from_secs(3600);
    let now = Instant::now();
    let mut g = DOWNLOADS.lock();
    let d = g.get_or_insert_with(Downloads::default);
    d.started.retain(|_, v| {
        while v.front().is_some_and(|t| now.duration_since(*t) > hour) {
            v.pop_front();
        }
        !v.is_empty()
    });
    let starts = d.started.get(&key).map_or(0, |v| v.len());
    if starts >= PER_HOUR {
        let oldest = d.started.get(&key).and_then(|v| v.front().copied()).unwrap_or(now);
        return Err(hour.saturating_sub(now.duration_since(oldest)).max(Duration::from_secs(1)));
    }
    let mine = d.active.get(&key).copied().unwrap_or(0);
    let all: usize = d.active.values().sum();
    if mine >= PER_ADDRESS || all >= AT_ONCE {
        return Err(Duration::from_secs(30));
    }
    d.started.entry(key.clone()).or_default().push_back(now);
    *d.active.entry(key.clone()).or_default() += 1;
    Ok(Slot { key })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_names_go_both_ways_and_nothing_else_passes() {
        assert_eq!(parse_name("12C-1234-1.bin"), Some(("12C".into(), 0x1234, 1, false)));
        assert_eq!(parse_name("5A-E1C1C0DE-12.zip"), Some(("5A".into(), 0xE1C1_C0DE, 12, true)));
        for bad in ["12C-1234-1.exe", "../x-1234-1.bin", "12C-1234.bin", "12C-1234-1-2.bin", "12C-ZZ-1.bin", "12C12341.bin"] {
            assert_eq!(parse_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn content_names_stay_inside_the_archive() {
        assert_eq!(entry_name("logo/a.png").as_deref(), Some("logo/a.png"));
        assert_eq!(entry_name("/etc/../a.png").as_deref(), Some("etc/a.png"));
        assert_eq!(entry_name("C:\\x\\y.xml").as_deref(), Some("C/x/y.xml"));
        assert_eq!(entry_name("..").as_deref(), None);
        assert_eq!(entry_name("").as_deref(), None);
    }

    #[test]
    fn a_stored_zip_has_its_entries_where_the_central_directory_says() {
        let z = zip_stored(&[("a.xml".into(), b"hello"), ("b/c.png".into(), &[1, 2, 3])], (0, 0x21));
        // end of central directory: 2 entries, the directory where it says
        let e = z.len() - 22;
        assert_eq!(&z[e..e + 4], &0x0605_4b50u32.to_le_bytes());
        assert_eq!(u16::from_le_bytes([z[e + 10], z[e + 11]]), 2);
        let cd = u32::from_le_bytes([z[e + 16], z[e + 17], z[e + 18], z[e + 19]]) as usize;
        assert_eq!(&z[cd..cd + 4], &0x0201_4b50u32.to_le_bytes());
        // its first entry: the name and where the entry's local header is
        assert_eq!(u16::from_le_bytes([z[cd + 28], z[cd + 29]]), 5);
        assert_eq!(u32::from_le_bytes([z[cd + 42], z[cd + 43], z[cd + 44], z[cd + 45]]), 0);
        assert_eq!(&z[cd + 46..cd + 51], b"a.xml");
        // the second one right after it
        let cd2 = cd + 46 + 5;
        assert_eq!(&z[cd2..cd2 + 4], &0x0201_4b50u32.to_le_bytes());
        assert_eq!(&z[cd2 + 46..cd2 + 53], b"b/c.png");
        // the first entry's data right after its local header and name
        assert_eq!(&z[0..4], &0x0403_4b50u32.to_le_bytes());
        assert_eq!(&z[30..35], b"a.xml");
        assert_eq!(&z[35..40], b"hello");
        let mut crc = flate2::Crc::new();
        crc.update(b"hello");
        assert_eq!(u32::from_le_bytes([z[14], z[15], z[16], z[17]]), crc.sum());
    }

    #[test]
    fn an_address_gets_a_few_downloads_an_hour_and_two_at_once() {
        let ip = "2001:db8:1:2::5";
        let a = slot(ip).unwrap();
        let b = slot("2001:db8:1:2::6").unwrap();
        assert!(slot("2001:db8:1:2:aaaa::1").is_err(), "a third at once from the same /64");
        drop(a);
        drop(b);
        for _ in 2..PER_HOUR {
            drop(slot(ip).unwrap());
        }
        assert!(slot(ip).is_err(), "more than {PER_HOUR} an hour");
        assert!(slot("192.0.2.7").is_ok());
    }
}
