//! The receiver's position from a GPS (Settings > Webserver > GPS): the
//! phone's (the Android app sends its fixes, `/desktop/location`), a USB GPS
//! that speaks NMEA on a serial port, or gpsd. A fix that moves the receiver
//! far enough becomes its location (radio/gps.rs): the TII distances, the
//! server map.
//!
//! The dead zone: around a place (home), others see no position, or a made-up
//! one inside the zone that stays the same (it cannot be averaged out of many
//! looks); the admin sees the real one (`Settings::public_location`).

use crate::config::Location;
use crate::radio::Command;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpsSource {
    #[default]
    Off,
    /// The phone of the Android app.
    Phone,
    /// A GPS on a serial port (USB) that speaks NMEA 0183.
    Serial,
    /// gpsd (its JSON protocol).
    Gpsd,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GpsConfig {
    pub source: GpsSource,
    /// The serial port: /dev/ttyACM0, /dev/ttyUSB0, COM3; empty: the first USB GPS found.
    pub device: String,
    /// Of the serial port; most USB GPS are 9600 or 4800 (USB CDC ones take any).
    pub baud: u32,
    /// gpsd: host:port.
    pub host: String,
}

impl Default for GpsConfig {
    fn default() -> Self {
        GpsConfig { source: GpsSource::Off, device: String::new(), baud: 9600, host: "127.0.0.1:2947".into() }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeadZoneMode {
    /// Others see no position.
    #[default]
    Hide,
    /// Others see a made-up point inside the zone, always the same one.
    Random,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DeadZone {
    pub enabled: bool,
    pub lat: f64,
    pub lon: f64,
    /// Metres.
    pub radius: u32,
    pub mode: DeadZoneMode,
    /// Where the made-up point lies: chosen once, never shown.
    pub seed: u64,
}

impl Default for DeadZone {
    fn default() -> Self {
        DeadZone { enabled: false, lat: 0.0, lon: 0.0, radius: 2000, mode: DeadZoneMode::Hide, seed: rand::random() }
    }
}

/// Metres between two points.
pub fn distance_m(a: &Location, b: &Location) -> f64 {
    crate::txdb::distance_azimuth(a.lat, a.lon, b.lat, b.lon).0 * 1000.0
}

impl DeadZone {
    /// What others may see of the receiver at `loc`.
    pub fn public(&self, loc: Option<&Location>) -> Option<Location> {
        let loc = loc?;
        if !self.enabled || self.radius == 0 {
            return Some(loc.clone());
        }
        let centre = Location { lat: self.lat, lon: self.lon };
        if distance_m(loc, &centre) > f64::from(self.radius) {
            return Some(loc.clone());
        }
        match self.mode {
            DeadZoneMode::Hide => None,
            DeadZoneMode::Random => Some(self.stand_in()),
        }
    }

    /// A point inside the zone (an even spread over a ring of 30 to 95 % of
    /// its radius), the same for the same seed: never near the centre, which
    /// is usually the place hidden.
    fn stand_in(&self) -> Location {
        let a = (self.seed & 0xffff_ffff) as f64 / 4_294_967_296.0 * std::f64::consts::TAU;
        let u = (self.seed >> 32) as f64 / 4_294_967_296.0;
        let r = (0.3f64.powi(2) + u * (0.95f64.powi(2) - 0.3f64.powi(2))).sqrt() * f64::from(self.radius);
        let dlat = r * a.cos() / 111_320.0;
        let dlon = r * a.sin() / (111_320.0 * self.lat.to_radians().cos().max(0.01));
        Location { lat: self.lat + dlat, lon: self.lon + dlon }
    }
}

/// A position from a GPS.
#[derive(Clone, Debug)]
pub struct Fix {
    pub lat: f64,
    pub lon: f64,
    /// Metres, when the GPS says (or HDOP gives an idea).
    pub accuracy: Option<f32>,
    pub source: GpsSource,
}

impl Fix {
    pub fn location(&self) -> Location {
        Location { lat: self.lat, lon: self.lon }
    }

    fn valid(&self) -> bool {
        self.lat.is_finite()
            && self.lon.is_finite()
            && self.lat.abs() <= 90.0
            && self.lon.abs() <= 180.0
            && (self.lat != 0.0 || self.lon != 0.0)
    }
}

/// "4916.45,N" → 49.274166…
fn coordinate(value: &str, hemisphere: &str) -> Option<f64> {
    let v: f64 = value.parse().ok()?;
    let degrees = (v / 100.0).trunc();
    let d = degrees + (v - degrees * 100.0) / 60.0;
    match hemisphere {
        "N" | "E" => Some(d),
        "S" | "W" => Some(-d),
        _ => None,
    }
}

/// A position out of one NMEA sentence: RMC (status A) or GGA (a fix).
pub fn parse_nmea(line: &str) -> Option<Fix> {
    let line = line.trim();
    let body = line.strip_prefix('$')?;
    // (the checksum, when there is one, must be right)
    let body = match body.split_once('*') {
        Some((b, sum)) => {
            let want = u8::from_str_radix(sum.get(..2)?, 16).ok()?;
            let got = b.bytes().fold(0u8, |x, c| x ^ c);
            if want != got {
                return None;
            }
            b
        }
        None => body,
    };
    let f: Vec<&str> = body.split(',').collect();
    let kind = f.first()?.get(2..)?;
    let fix = match kind {
        "RMC" if f.get(2) == Some(&"A") => Fix {
            lat: coordinate(f.get(3)?, f.get(4)?)?,
            lon: coordinate(f.get(5)?, f.get(6)?)?,
            accuracy: None,
            source: GpsSource::Serial,
        },
        "GGA" if f.get(6).and_then(|q| q.parse::<u8>().ok()).is_some_and(|q| q > 0) => Fix {
            lat: coordinate(f.get(2)?, f.get(3)?)?,
            lon: coordinate(f.get(4)?, f.get(5)?)?,
            // (HDOP times the 5 m a good receiver makes of 1)
            accuracy: f.get(8).and_then(|h| h.parse::<f32>().ok()).map(|h| h * 5.0),
            source: GpsSource::Serial,
        },
        _ => return None,
    };
    fix.valid().then_some(fix)
}

/// A position out of one gpsd JSON line (a TPV report with a 2D or 3D fix).
pub fn parse_gpsd(line: &str) -> Option<Fix> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    if v["class"] != "TPV" || v["mode"].as_u64().unwrap_or(0) < 2 {
        return None;
    }
    let accuracy = v["eph"].as_f64().or_else(|| Some(v["epx"].as_f64()?.max(v["epy"].as_f64()?))).map(|a| a as f32);
    let fix = Fix { lat: v["lat"].as_f64()?, lon: v["lon"].as_f64()?, accuracy, source: GpsSource::Gpsd };
    fix.valid().then_some(fix)
}

/// What the settings show of the GPS.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// "off", "connecting", "waiting" (no fix yet), "fix", "error"
    pub state: String,
    pub message: String,
    pub last: Option<(Fix, Instant)>,
}

impl Status {
    pub fn json(&self) -> Value {
        json!({
            "state": self.state,
            "message": self.message,
            "fix": self.last.as_ref().map(|(f, at)| json!({
                "lat": f.lat, "lon": f.lon, "accuracy": f.accuracy, "age": at.elapsed().as_secs(),
            })),
        })
    }
}

static APP_GPS: AtomicBool = AtomicBool::new(false);
static APP_SERVE: AtomicBool = AtomicBool::new(false);

/// What the Android app is told (/desktop/app): use the phone's GPS, keep
/// running for others (the tunnel).
pub fn set_app_wants(gps: bool, serve: bool) {
    APP_GPS.store(gps, Ordering::Relaxed);
    APP_SERVE.store(serve, Ordering::Relaxed);
}

pub fn app_wants() -> (bool, bool) {
    (APP_GPS.load(Ordering::Relaxed), APP_SERVE.load(Ordering::Relaxed))
}

/// The thread that reads a serial GPS or gpsd and sends its fixes to the radio thread.
pub struct GpsInput {
    config: GpsConfig,
    stop: Arc<AtomicBool>,
    pub status: Arc<parking_lot::Mutex<Status>>,
}

impl GpsInput {
    pub fn new() -> Self {
        GpsInput {
            config: GpsConfig::default(),
            stop: Arc::new(AtomicBool::new(true)),
            status: Arc::new(parking_lot::Mutex::new(Status { state: "off".into(), ..Default::default() })),
        }
    }

    /// Start, restart or stop the reading for the settings.
    pub fn apply(&mut self, config: &GpsConfig, radio: &crossbeam_channel::Sender<Command>) {
        if *config == self.config && !self.stop.load(Ordering::Relaxed) {
            return;
        }
        self.stop.store(true, Ordering::Relaxed);
        self.config = config.clone();
        let state = match config.source {
            GpsSource::Off => "off",
            // (the app sends its fixes: waiting for the first one)
            GpsSource::Phone => "waiting",
            GpsSource::Serial | GpsSource::Gpsd => "connecting",
        };
        *self.status.lock() = Status { state: state.into(), ..Default::default() };
        if !matches!(config.source, GpsSource::Serial | GpsSource::Gpsd) {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        let (config, status, radio) = (config.clone(), self.status.clone(), radio.clone());
        let _ = std::thread::Builder::new().name("gps".into()).spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let r = match config.source {
                    GpsSource::Serial => read_serial(&config, &stop, &status, &radio),
                    _ => read_gpsd(&config, &stop, &status, &radio),
                };
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Err(e) = r {
                    let mut s = status.lock();
                    if s.message != e {
                        log::warn!("GPS: {e}");
                    }
                    s.state = "error".into();
                    s.message = e;
                }
                // (unplugged, gpsd restarted: again in a while)
                for _ in 0..50 {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
    }
}

impl Default for GpsInput {
    fn default() -> Self {
        Self::new()
    }
}

/// A fix to the radio thread, at most one a second (a GPS sends several).
fn deliver(fix: Fix, last: &mut Option<Instant>, status: &parking_lot::Mutex<Status>, radio: &crossbeam_channel::Sender<Command>) {
    {
        let mut s = status.lock();
        s.state = "fix".into();
        s.message.clear();
        s.last = Some((fix.clone(), Instant::now()));
    }
    if last.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
        return;
    }
    *last = Some(Instant::now());
    let _ = radio.send(Command::Gps(fix));
}

/// Lines from a reader until stopped, a fix of each that has one; silence
/// for 10 s ends it (the GPS is gone).
fn read_lines(
    mut reader: impl BufRead,
    parse: fn(&str) -> Option<Fix>,
    stop: &AtomicBool,
    status: &parking_lot::Mutex<Status>,
    radio: &crossbeam_channel::Sender<Command>,
) -> Result<(), String> {
    let mut last = None;
    let mut heard = Instant::now();
    let mut line = String::new();
    while !stop.load(Ordering::Relaxed) {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => {
                if heard.elapsed() > Duration::from_secs(10) {
                    return Err("the GPS sends nothing".into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(_) => {
                heard = Instant::now();
                match parse(&line) {
                    Some(fix) => deliver(fix, &mut last, status, radio),
                    None => {
                        let mut s = status.lock();
                        if s.state != "fix" || s.last.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(10)) {
                            s.state = "waiting".into();
                        }
                    }
                }
            }
            Err(e)
                if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) =>
            {
                if heard.elapsed() > Duration::from_secs(10) {
                    return Err("the GPS sends nothing".into());
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

fn read_gpsd(
    config: &GpsConfig,
    stop: &AtomicBool,
    status: &parking_lot::Mutex<Status>,
    radio: &crossbeam_channel::Sender<Command>,
) -> Result<(), String> {
    use std::net::ToSocketAddrs;
    let host = if config.host.trim().is_empty() { "127.0.0.1:2947" } else { config.host.trim() };
    let host = if host.contains(':') { host.to_string() } else { format!("{host}:2947") };
    let addr = host.to_socket_addrs().map_err(|e| format!("gpsd {host}: {e}"))?.next().ok_or_else(|| format!("gpsd {host}: no address"))?;
    let mut s = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(|e| format!("gpsd {host}: {e}"))?;
    s.set_read_timeout(Some(Duration::from_millis(500))).ok();
    s.write_all(b"?WATCH={\"enable\":true,\"json\":true};\n").map_err(|e| format!("gpsd {host}: {e}"))?;
    status.lock().state = "waiting".into();
    log::info!("GPS: gpsd {host}");
    read_lines(BufReader::new(s), parse_gpsd, stop, status, radio)
}

fn read_serial(
    config: &GpsConfig,
    stop: &AtomicBool,
    status: &parking_lot::Mutex<Status>,
    radio: &crossbeam_channel::Sender<Command>,
) -> Result<(), String> {
    let device = if config.device.trim().is_empty() {
        serial::find().ok_or("no USB GPS found: name its port")?
    } else {
        config.device.trim().to_string()
    };
    let port = serial::open(&device, config.baud).map_err(|e| format!("{device}: {e}"))?;
    status.lock().state = "waiting".into();
    log::info!("GPS: {device} at {} baud", config.baud);
    read_lines(BufReader::new(port), parse_nmea, stop, status, radio)
}

/// The serial port of a USB GPS: raw, the baud rate set, reads that return
/// after half a second without data.
mod serial {
    #[cfg(unix)]
    pub fn find() -> Option<String> {
        // (by-id names a u-blox, a GNSS or GPS receiver; else the first CDC port)
        if let Ok(rd) = std::fs::read_dir("/dev/serial/by-id") {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_lowercase();
                if n.contains("u-blox") || n.contains("gnss") || n.contains("gps") {
                    return Some(e.path().display().to_string());
                }
            }
        }
        ["/dev/ttyACM0", "/dev/ttyUSB0"].iter().find(|p| std::path::Path::new(p).exists()).map(|p| p.to_string())
    }

    #[cfg(windows)]
    pub fn find() -> Option<String> {
        None
    }

    #[cfg(unix)]
    pub fn open(path: &str, baud: u32) -> std::io::Result<std::fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let f = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(path)?;
        let speed = match baud {
            4800 => libc::B4800,
            19200 => libc::B19200,
            38400 => libc::B38400,
            57600 => libc::B57600,
            115200 => libc::B115200,
            _ => libc::B9600,
        };
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(f.as_raw_fd(), &mut t) == 0 {
                libc::cfmakeraw(&mut t);
                libc::cfsetispeed(&mut t, speed);
                libc::cfsetospeed(&mut t, speed);
                t.c_cflag |= libc::CLOCAL | libc::CREAD;
                t.c_cc[libc::VMIN] = 0;
                t.c_cc[libc::VTIME] = 5;
                libc::tcsetattr(f.as_raw_fd(), libc::TCSANOW, &t);
            }
        }
        Ok(f)
    }

    #[cfg(windows)]
    pub fn open(path: &str, baud: u32) -> std::io::Result<std::fs::File> {
        use std::ffi::c_void;
        use std::os::windows::io::AsRawHandle;
        #[repr(C)]
        struct Dcb {
            len: u32,
            baud: u32,
            flags: u32,
            reserved: u16,
            xon_lim: u16,
            xoff_lim: u16,
            byte_size: u8,
            parity: u8,
            stop_bits: u8,
            xon: i8,
            xoff: i8,
            error: i8,
            eof: i8,
            event: i8,
            reserved1: u16,
        }
        #[repr(C)]
        struct CommTimeouts {
            read_interval: u32,
            read_multiplier: u32,
            read_constant: u32,
            write_multiplier: u32,
            write_constant: u32,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCommState(h: *mut c_void, dcb: *mut Dcb) -> i32;
            fn SetCommState(h: *mut c_void, dcb: *const Dcb) -> i32;
            fn SetCommTimeouts(h: *mut c_void, t: *const CommTimeouts) -> i32;
        }
        // (COM10 and up only as \\.\COM10)
        let name = if path.starts_with(r"\\.\") { path.to_string() } else { format!(r"\\.\{path}") };
        let f = std::fs::OpenOptions::new().read(true).write(true).open(name)?;
        let h = f.as_raw_handle();
        unsafe {
            let mut d: Dcb = std::mem::zeroed();
            d.len = std::mem::size_of::<Dcb>() as u32;
            if GetCommState(h, &mut d) != 0 {
                d.baud = baud;
                d.byte_size = 8;
                d.parity = 0;
                d.stop_bits = 0;
                // fBinary, DTR on (some GPS send only then), no flow control
                d.flags = 0x11;
                SetCommState(h, &d);
            }
            let t = CommTimeouts {
                read_interval: u32::MAX,
                read_multiplier: u32::MAX,
                read_constant: 500,
                write_multiplier: 0,
                write_constant: 500,
            };
            SetCommTimeouts(h, &t);
        }
        Ok(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nmea_rmc_and_gga() {
        let rmc = parse_nmea("$GPRMC,123519,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W*6A").unwrap();
        assert!((rmc.lat - 48.1173).abs() < 1e-4 && (rmc.lon - 11.516_666).abs() < 1e-4);
        let gga = parse_nmea("$GNGGA,092750.000,5321.6802,N,00630.3372,W,1,8,1.03,61.7,M,55.2,M,,*68").unwrap();
        assert!((gga.lat - 53.361_336).abs() < 1e-5 && (gga.lon + 6.505_62).abs() < 1e-5);
        assert!(gga.accuracy.is_some_and(|a| (a - 5.15).abs() < 1e-3));
        // (no fix, a wrong checksum, another sentence: nothing)
        assert!(parse_nmea("$GPRMC,123519,V,,,,,,,230394,,*00").is_none());
        assert!(parse_nmea("$GPRMC,123519,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W*6B").is_none());
        assert!(parse_nmea("$GPGSV,3,1,11,03,03,111,00,04,15,270,00,06,01,010,00,13,06,292,00*74").is_none());
        assert!(parse_nmea("$GPGGA,092750.000,,,,,0,0,,,M,,M,,*").is_none());
    }

    #[test]
    fn gpsd_tpv() {
        let f = parse_gpsd(r#"{"class":"TPV","device":"/dev/ttyACM0","mode":3,"lat":50.1234,"lon":19.4321,"eph":7.5}"#).unwrap();
        assert_eq!((f.lat, f.lon, f.accuracy), (50.1234, 19.4321, Some(7.5)));
        assert!(parse_gpsd(r#"{"class":"TPV","mode":1}"#).is_none());
        assert!(parse_gpsd(r#"{"class":"SKY","satellites":[]}"#).is_none());
    }

    #[test]
    fn dead_zone_hides_or_makes_up_inside_only() {
        let home = Location { lat: 49.8, lon: 19.0 };
        let near = Location { lat: 49.805, lon: 19.002 };
        let far = Location { lat: 50.1, lon: 19.9 };
        let mut z =
            DeadZone { enabled: true, lat: home.lat, lon: home.lon, radius: 2000, mode: DeadZoneMode::Hide, seed: 0x1234_5678_9abc_def0 };
        assert_eq!(z.public(Some(&near)), None);
        assert_eq!(z.public(Some(&far)), Some(far.clone()));
        z.mode = DeadZoneMode::Random;
        let a = z.public(Some(&near)).unwrap();
        let b = z.public(Some(&home)).unwrap();
        // (the same made-up point wherever inside, in the zone, not near its centre)
        assert_eq!(a, b);
        assert!(distance_m(&a, &home) <= 1910.0 && distance_m(&a, &home) >= 590.0);
        // (also with a seed whose bits would put it at the centre)
        z.seed = 1234;
        let c = z.public(Some(&near)).unwrap();
        assert!(distance_m(&c, &home) >= 590.0 && distance_m(&c, &home) <= 1910.0, "{}", distance_m(&c, &home));
        z.enabled = false;
        assert_eq!(z.public(Some(&near)), Some(near));
    }
}
