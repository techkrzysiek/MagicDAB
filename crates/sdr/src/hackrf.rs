//! HackRF One input via libhackrf loaded at runtime. Receive only: the
//! transmit functions of the library are not even looked up. The RF
//! amplifier is switched off at every start and nothing here can switch it
//! on (it is meant for faint signals and takes damage from strong ones).
//! The LNA (0–40 dB, steps of 8) and VGA (0–62 dB, steps of 2) gains follow
//! a table of their sum in 2 dB steps, which the software AGC and the
//! server's per-channel gain optimiser walk as with an RTL-SDR (or a manual
//! gain picks). 2.048 MS/s, a 1.75 MHz baseband filter.

use crate::agc::{default_gain_index, next_index, room_db, Level, SoftAgc};
use crate::{DeviceStatus, GainMode, InputDevice, SampleCallback, SAMPLE_RATE};
use libloading::{Library, Symbol};
use num_complex::Complex32;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

type Dev = *mut c_void;

/// libhackrf's `hackrf_transfer` (its first fields, the same in every version).
#[repr(C)]
struct Transfer {
    device: Dev,
    buffer: *mut u8,
    buffer_length: c_int,
    valid_length: c_int,
    rx_ctx: *mut c_void,
    tx_ctx: *mut c_void,
}

type RxCb = unsafe extern "C" fn(*mut Transfer) -> c_int;

struct Api {
    _lib: Library,
    init: unsafe extern "C" fn() -> c_int,
    open_by_serial: unsafe extern "C" fn(*const c_char, *mut Dev) -> c_int,
    close: unsafe extern "C" fn(Dev) -> c_int,
    set_freq: unsafe extern "C" fn(Dev, u64) -> c_int,
    set_sample_rate: unsafe extern "C" fn(Dev, f64) -> c_int,
    compute_bw: unsafe extern "C" fn(u32) -> u32,
    set_bw: unsafe extern "C" fn(Dev, u32) -> c_int,
    set_lna: unsafe extern "C" fn(Dev, u32) -> c_int,
    set_vga: unsafe extern "C" fn(Dev, u32) -> c_int,
    set_amp: unsafe extern "C" fn(Dev, u8) -> c_int,
    /// Power on the antenna port (bias): kept off.
    set_antenna_power: Option<unsafe extern "C" fn(Dev, u8) -> c_int>,
    start_rx: unsafe extern "C" fn(Dev, RxCb, *mut c_void) -> c_int,
    stop_rx: unsafe extern "C" fn(Dev) -> c_int,
    error_name: unsafe extern "C" fn(c_int) -> *const c_char,
}

unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn library_names() -> &'static [&'static str] {
    if cfg!(target_os = "windows") {
        &["hackrf.dll", "libhackrf.dll"]
    } else if cfg!(target_os = "macos") {
        &["libhackrf.0.dylib", "libhackrf.dylib", "/opt/homebrew/lib/libhackrf.dylib", "/usr/local/lib/libhackrf.dylib"]
    } else {
        &["libhackrf.so.0", "libhackrf.so", "/usr/local/lib/libhackrf.so.0"]
    }
}

fn load_api() -> Result<Api, String> {
    let mut last_err = String::new();
    for name in library_names() {
        match unsafe { Library::new(name) } {
            Ok(lib) => unsafe {
                macro_rules! sym {
                    ($n:expr) => {{
                        let s: Symbol<_> = lib.get($n).map_err(|e| e.to_string())?;
                        *s
                    }};
                }
                let set_antenna_power =
                    lib.get(b"hackrf_set_antenna_enable\0").ok().map(|s: Symbol<unsafe extern "C" fn(Dev, u8) -> c_int>| *s);
                let api = Api {
                    init: sym!(b"hackrf_init\0"),
                    open_by_serial: sym!(b"hackrf_open_by_serial\0"),
                    close: sym!(b"hackrf_close\0"),
                    set_freq: sym!(b"hackrf_set_freq\0"),
                    set_sample_rate: sym!(b"hackrf_set_sample_rate\0"),
                    compute_bw: sym!(b"hackrf_compute_baseband_filter_bw\0"),
                    set_bw: sym!(b"hackrf_set_baseband_filter_bandwidth\0"),
                    set_lna: sym!(b"hackrf_set_lna_gain\0"),
                    set_vga: sym!(b"hackrf_set_vga_gain\0"),
                    set_amp: sym!(b"hackrf_set_amp_enable\0"),
                    set_antenna_power,
                    start_rx: sym!(b"hackrf_start_rx\0"),
                    stop_rx: sym!(b"hackrf_stop_rx\0"),
                    error_name: sym!(b"hackrf_error_name\0"),
                    _lib: lib,
                };
                let r = (api.init)();
                if r != 0 {
                    return Err(format!("hackrf_init failed ({r})"));
                }
                return Ok(api);
            },
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!("libhackrf not found ({last_err})"))
}

fn api() -> Result<&'static Api, String> {
    use std::sync::OnceLock;
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(load_api).as_ref().map_err(|e| e.clone())
}

fn error(api: &Api, what: &str, r: c_int) -> String {
    let name = unsafe { CStr::from_ptr((api.error_name)(r)) }.to_string_lossy().to_string();
    format!("{what}: {name} ({r})")
}

/// A step of the gain table: the LNA and VGA gains (dB).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub lna: u32,
    pub vga: u32,
}

impl Step {
    pub fn db(&self) -> f32 {
        (self.lna + self.vga) as f32
    }
}

/// The gains the AGC and a manual gain choose from: every 2 dB of the sum,
/// 0 to 102 dB, the LNA about half of it in its steps of 8 (up to 40), the
/// VGA the rest (up to 62). The LNA comes early for the noise figure, the
/// VGA makes the small steps.
pub fn gain_table() -> Vec<Step> {
    (0..=51u32)
        .map(|k| {
            let sum = 2 * k;
            let lna = ((sum / 2 + 4) / 8 * 8).min(40).max(sum.saturating_sub(62).div_ceil(8) * 8);
            Step { lna, vga: sum - lna }
        })
        .collect()
}

/// Signed 8 bit I/Q (HackRF) to complex floats, without the DC offset of the
/// receiver (its local oscillator leaks into the middle of the band; the DC
/// carrier of DAB is unused anyway).
struct Converter {
    dc: Complex32,
}

impl Converter {
    fn convert(&mut self, buf: &[u8], out: &mut Vec<Complex32>) {
        out.clear();
        out.reserve(buf.len() / 2);
        let mut dc = self.dc;
        for c in buf.chunks_exact(2) {
            let s = Complex32::new(c[0] as i8 as f32 / 128.0, c[1] as i8 as f32 / 128.0);
            // (a slow mean: a few tens of milliseconds)
            dc += (s - dc) * 1.0e-4;
            out.push(s - dc);
        }
        self.dc = dc;
    }
}

struct Shared {
    dev: DevPtr,
    callback: SampleCallback,
    converter: Mutex<(Converter, Vec<Complex32>)>,
    /// Control calls one at a time (the gain thread runs beside a retune),
    /// with the step set now (`None`: not known, both gains are set again).
    ctrl: Mutex<Option<Step>>,
    agc: Mutex<SoftAgc>,
    table: Vec<Step>,
    gain_index: AtomicUsize,
    gain_ceiling: AtomicUsize,
    /// Asked for by the AGC in the receive callback, set by the gain thread
    /// (a control transfer from libhackrf's transfer thread could wait on itself).
    gain_request: AtomicUsize,
    software_agc: AtomicBool,
    stop: AtomicBool,
    level: Level,
}

impl Shared {
    fn set_gain_index(&self, api: &Api, i: usize) {
        let Some(&step) = self.table.get(i) else { return };
        let mut set = self.ctrl.lock().unwrap();
        let dev = self.dev.0;
        let lna_changes = set.is_none_or(|c| c.lna != step.lna);
        let vga_changes = set.is_none_or(|c| c.vga != step.vga);
        let lna_ok = || !lna_changes || unsafe { (api.set_lna)(dev, step.lna) } == 0;
        let vga_ok = || !vga_changes || unsafe { (api.set_vga)(dev, step.vga) } == 0;
        // (the gain that goes down first: no moment with both up, which could clip)
        let (first, second): (&dyn Fn() -> bool, &dyn Fn() -> bool) =
            if set.is_some_and(|c| step.lna < c.lna) { (&lna_ok, &vga_ok) } else { (&vga_ok, &lna_ok) };
        let ok = first() && second();
        if ok {
            *set = Some(step);
            self.gain_index.store(i, Ordering::Relaxed);
            log::debug!("HackRF: LNA {} dB, VGA {} dB", step.lna, step.vga);
        } else {
            *set = None;
            log::warn!("HackRF: cannot set LNA {} dB, VGA {} dB", step.lna, step.vga);
        }
    }
}

unsafe extern "C" fn rx_cb(t: *mut Transfer) -> c_int {
    let t = &*t;
    let sh = &*(t.rx_ctx as *const Shared);
    if sh.stop.load(Ordering::Relaxed) {
        return -1;
    }
    let data = std::slice::from_raw_parts(t.buffer, t.valid_length.max(0) as usize);
    let mut g = sh.converter.lock().unwrap();
    let (conv, samples) = &mut *g;
    conv.convert(data, samples);
    (sh.callback)(samples);
    agc_step(sh, samples);
    0
}

fn agc_step(sh: &Shared, samples: &[Complex32]) {
    let i = sh.gain_index.load(Ordering::Relaxed);
    let up_ratio = match (sh.table.get(i), sh.table.get(i + 1)) {
        (Some(a), Some(b)) => 10f32.powf((b.db() - a.db()) / 10.0),
        _ => 1.0,
    };
    let mut agc = sh.agc.lock().unwrap();
    agc.feed_cf32(samples);
    let windows = agc.windows;
    let action = agc.evaluate(up_ratio);
    if agc.windows != windows {
        sh.level.evaluated(i, agc.mean_power);
    }
    drop(agc);
    if sh.software_agc.load(Ordering::Relaxed) {
        let ceiling = sh.gain_ceiling.load(Ordering::Relaxed);
        if let Some(n) = next_index(action, i, ceiling, sh.table.len()) {
            sh.gain_request.store(n, Ordering::Relaxed);
        }
    }
}

fn gain_thread(sh: Arc<Shared>) {
    let Ok(api) = api() else { return };
    while !sh.stop.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(40));
        let n = sh.gain_request.swap(usize::MAX, Ordering::Relaxed);
        if n != usize::MAX && sh.software_agc.load(Ordering::Relaxed) && n != sh.gain_index.load(Ordering::Relaxed) {
            sh.set_gain_index(api, n);
        }
    }
}

struct DevPtr(Dev);
unsafe impl Send for DevPtr {}
unsafe impl Sync for DevPtr {}

pub struct HackRf {
    serial: String,
    dev: Option<DevPtr>,
    /// Lives until the device is closed: libhackrf's callback gets a pointer to it.
    shared: Option<Arc<Shared>>,
    gain_thread: Option<JoinHandle<()>>,
    ceiling: Option<usize>,
    mode: GainMode,
    frequency: u32,
    error: Option<String>,
    name: String,
}

unsafe impl Send for HackRf {}

impl HackRf {
    /// `serial`: of the HackRF to open (the end of it is enough), empty for the first one.
    pub fn new(serial: String) -> Self {
        HackRf {
            serial,
            dev: None,
            shared: None,
            gain_thread: None,
            ceiling: None,
            mode: GainMode::Software,
            frequency: 0,
            error: None,
            name: String::new(),
        }
    }

    fn open(&mut self, frequency: u32, callback: SampleCallback) -> Result<(), String> {
        let api = api()?;
        let serial = CString::new(self.serial.trim()).map_err(|_| "bad serial number".to_string())?;
        let mut dev: Dev = std::ptr::null_mut();
        let r = unsafe { (api.open_by_serial)(if self.serial.trim().is_empty() { std::ptr::null() } else { serial.as_ptr() }, &mut dev) };
        if r != 0 || dev.is_null() {
            return Err(error(api, "cannot open the HackRF", r));
        }
        self.dev = Some(DevPtr(dev));
        unsafe {
            // receive only, the amplifier off whatever was set before, no
            // power on the antenna port
            let r = (api.set_amp)(dev, 0);
            if r != 0 {
                return Err(error(api, "hackrf_set_amp_enable(0)", r));
            }
            if let Some(f) = api.set_antenna_power {
                f(dev, 0);
            }
            let r = (api.set_sample_rate)(dev, SAMPLE_RATE as f64);
            if r != 0 {
                return Err(error(api, "hackrf_set_sample_rate", r));
            }
            (api.set_bw)(dev, (api.compute_bw)(1_750_000));
            let r = (api.set_freq)(dev, frequency as u64);
            if r != 0 {
                return Err(error(api, "hackrf_set_freq", r));
            }
        }
        let table = gain_table();
        let tenths: Vec<i32> = table.iter().map(|s| (s.db() * 10.0).round() as i32).collect();
        let start = default_gain_index(&tenths);
        let ceiling = self.ceiling.unwrap_or(start).min(table.len() - 1);
        let shared = Arc::new(Shared {
            dev: DevPtr(dev),
            callback,
            converter: Mutex::new((Converter { dc: Complex32::new(0.0, 0.0) }, Vec::new())),
            ctrl: Mutex::new(None),
            agc: Mutex::new(SoftAgc::new()),
            table,
            gain_index: AtomicUsize::new(start.min(ceiling)),
            gain_ceiling: AtomicUsize::new(ceiling),
            gain_request: AtomicUsize::new(usize::MAX),
            software_agc: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            level: Level::default(),
        });
        self.shared = Some(shared.clone());
        self.frequency = frequency;
        self.apply_gain();
        let r = unsafe { (api.start_rx)(dev, rx_cb, Arc::as_ptr(&shared) as *mut c_void) };
        if r != 0 {
            return Err(error(api, "hackrf_start_rx", r));
        }
        let sh = shared.clone();
        self.gain_thread = std::thread::Builder::new().name("hackrf-gain".into()).spawn(move || gain_thread(sh)).ok();
        self.name = if self.serial.trim().is_empty() { "HackRF One".into() } else { format!("HackRF One {}", self.serial.trim()) };
        let step = shared.table[shared.gain_index.load(Ordering::Relaxed)];
        log::info!("HackRF: receiving at {} kHz, amplifier off, LNA {} dB, VGA {} dB", frequency / 1000, step.lna, step.vga);
        Ok(())
    }

    fn apply_gain(&self) {
        let (Some(sh), Ok(api)) = (&self.shared, api()) else { return };
        match &self.mode {
            // (it has no AGC of its own: the software one)
            GainMode::Software | GainMode::Hardware => {
                sh.software_agc.store(true, Ordering::Relaxed);
                let i = sh.gain_index.load(Ordering::Relaxed).min(sh.gain_ceiling.load(Ordering::Relaxed));
                sh.set_gain_index(api, i);
            }
            GainMode::Manual { index } => {
                sh.software_agc.store(false, Ordering::Relaxed);
                sh.set_gain_index(api, (*index).min(sh.table.len() - 1));
            }
        }
    }
}

impl InputDevice for HackRf {
    fn status(&self) -> DeviceStatus {
        let (gains, gi, level) = match &self.shared {
            Some(sh) => (sh.table.iter().map(Step::db).collect::<Vec<_>>(), Some(sh.gain_index.load(Ordering::Relaxed)), sh.level.load()),
            None => (Vec::new(), None, None),
        };
        let gain_db = gi.and_then(|i| gains.get(i).copied());
        let rf_level = level.and_then(|(i, power)| gains.get(i).map(|&g| crate::estimate_rf_level(g, power)));
        let gain_room = level.filter(|&(i, _)| Some(i) == gi).map(|(_, power)| room_db(power));
        DeviceStatus {
            kind: "hackrf".into(),
            name: self.name.clone(),
            connected: self.dev.is_some(),
            frequency: self.frequency,
            gain_db: gain_db.filter(|_| self.dev.is_some()),
            gain_index: gi,
            gains,
            rf_level,
            gain_room,
            error: self.error.clone(),
            // (without the serial number of the name)
            model: Some("HackRF One".into()),
            ..Default::default()
        }
    }

    fn start(&mut self, frequency: u32, callback: SampleCallback) -> Result<(), String> {
        self.stop();
        match self.open(frequency, callback) {
            Ok(()) => {
                self.error = None;
                Ok(())
            }
            Err(e) => {
                self.stop();
                self.error = Some(e.clone());
                Err(e)
            }
        }
    }

    fn tune(&mut self, frequency: u32) -> Result<(), String> {
        let (Some(dev), Some(sh), Ok(api)) = (&self.dev, &self.shared, api()) else { return Err("device not open".into()) };
        let r = {
            let _g = sh.ctrl.lock().unwrap();
            unsafe { (api.set_freq)(dev.0, frequency as u64) }
        };
        if r != 0 {
            return Err(error(api, "hackrf_set_freq", r));
        }
        sh.level.restart();
        sh.agc.lock().unwrap().new_channel();
        self.frequency = frequency;
        Ok(())
    }

    fn stop(&mut self) {
        let Ok(api) = api() else { return };
        if let Some(sh) = &self.shared {
            sh.stop.store(true, Ordering::Relaxed);
        }
        // (no control call of it while the device closes)
        if let Some(t) = self.gain_thread.take() {
            let _ = t.join();
        }
        if let Some(dev) = self.dev.take() {
            unsafe {
                (api.stop_rx)(dev.0);
                (api.close)(dev.0);
            }
        }
        // (the callback runs no more once the device is closed)
        self.shared = None;
    }

    fn set_gain_mode(&mut self, mode: GainMode) {
        self.mode = mode;
        self.apply_gain();
    }

    fn set_gain_ceiling(&mut self, index: Option<usize>, jump: bool) {
        self.ceiling = index;
        let (Some(sh), Ok(api)) = (&self.shared, api()) else { return };
        let tenths: Vec<i32> = sh.table.iter().map(|s| (s.db() * 10.0).round() as i32).collect();
        let c = index.unwrap_or_else(|| default_gain_index(&tenths)).min(sh.table.len() - 1);
        sh.gain_ceiling.store(c, Ordering::Relaxed);
        let i = sh.gain_index.load(Ordering::Relaxed);
        if sh.software_agc.load(Ordering::Relaxed) && (i > c || (jump && i != c)) {
            sh.gain_request.store(usize::MAX, Ordering::Relaxed);
            sh.set_gain_index(api, c);
        }
    }
}

impl Drop for HackRf {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gain_table_the_hackrf_can_set() {
        let t = gain_table();
        assert_eq!(t.len(), 52);
        assert_eq!(t[0], Step { lna: 0, vga: 0 });
        assert_eq!(t[51], Step { lna: 40, vga: 62 });
        for (k, s) in t.iter().enumerate() {
            // every 2 dB of the sum, gains it has, the LNA never going down
            assert_eq!(s.lna + s.vga, 2 * k as u32);
            assert!(s.lna % 8 == 0 && s.lna <= 40 && s.vga % 2 == 0 && s.vga <= 62, "{s:?}");
            if k > 0 {
                assert!(s.lna >= t[k - 1].lna);
            }
        }
        // the start of the AGC (about 40 dB)
        let tenths: Vec<i32> = t.iter().map(|s| (s.db() * 10.0).round() as i32).collect();
        assert_eq!(t[default_gain_index(&tenths)], Step { lna: 24, vga: 16 });
    }

    #[test]
    fn signed_samples_without_their_dc_offset() {
        let mut c = Converter { dc: Complex32::new(0.0, 0.0) };
        let mut out = Vec::new();
        // a constant offset fades out, the signal stays
        let buf: Vec<u8> = (0..200_000).flat_map(|i| [((i % 2) as i8 * 64 + 10) as u8, (-20i8) as u8]).collect();
        c.convert(&buf, &mut out);
        let tail = &out[out.len() - 1000..];
        let mean = tail.iter().sum::<Complex32>() / tail.len() as f32;
        assert!(mean.norm() < 0.01, "{mean}");
        assert!((tail[1].re - tail[0].re).abs() > 0.45);
    }
}
