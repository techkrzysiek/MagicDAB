//! RTL-SDR input via librtlsdr loaded at runtime.

use crate::agc::{default_gain_index, next_index, room_db, AgcAction, Level, SoftAgc};
use crate::{convert_u8, DeviceStatus, GainMode, InputDevice, SampleCallback, SAMPLE_RATE};
use libloading::{Library, Symbol};
use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::Mutex;
use std::thread::JoinHandle;

type Dev = *mut c_void;
type ReadCb = unsafe extern "C" fn(buf: *mut u8, len: u32, ctx: *mut c_void);

struct Api {
    _lib: Library,
    get_device_count: unsafe extern "C" fn() -> u32,
    get_device_name: unsafe extern "C" fn(u32) -> *const c_char,
    get_device_usb_strings: unsafe extern "C" fn(u32, *mut c_char, *mut c_char, *mut c_char) -> c_int,
    open: unsafe extern "C" fn(*mut Dev, u32) -> c_int,
    close: unsafe extern "C" fn(Dev) -> c_int,
    set_center_freq: unsafe extern "C" fn(Dev, u32) -> c_int,
    set_freq_correction: unsafe extern "C" fn(Dev, c_int) -> c_int,
    get_tuner_gains: unsafe extern "C" fn(Dev, *mut c_int) -> c_int,
    set_tuner_gain: unsafe extern "C" fn(Dev, c_int) -> c_int,
    set_tuner_gain_mode: unsafe extern "C" fn(Dev, c_int) -> c_int,
    set_sample_rate: unsafe extern "C" fn(Dev, u32) -> c_int,
    set_agc_mode: unsafe extern "C" fn(Dev, c_int) -> c_int,
    reset_buffer: unsafe extern "C" fn(Dev) -> c_int,
    read_async: unsafe extern "C" fn(Dev, ReadCb, *mut c_void, u32, u32) -> c_int,
    cancel_async: unsafe extern "C" fn(Dev) -> c_int,
    set_bias_tee: Option<unsafe extern "C" fn(Dev, c_int) -> c_int>,
    /// Android: a device the app opened (build/android/rtlsdr-open-fd.patch).
    open_fd: Option<unsafe extern "C" fn(*mut Dev, c_int) -> c_int>,
    get_usb_strings: Option<unsafe extern "C" fn(Dev, *mut c_char, *mut c_char, *mut c_char) -> c_int>,
    get_xtal_freq: Option<unsafe extern "C" fn(Dev, *mut u32, *mut u32) -> c_int>,
    get_tuner_type: Option<unsafe extern "C" fn(Dev) -> c_int>,
    set_tuner_bandwidth: Option<unsafe extern "C" fn(Dev, u32) -> c_int>,
    /// R820T/R828D gain by stage (build/rtlsdr-gain-stages.patch, or the
    /// librtlsdr/librtlsdr fork): LNA, mixer and VGA indices.
    set_tuner_gain_ext: Option<unsafe extern "C" fn(Dev, c_int, c_int, c_int) -> c_int>,
    /// The file it was loaded from (for the log).
    name: String,
}

unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn library_names() -> Vec<std::ffi::OsString> {
    let names: &[&str] = if cfg!(target_os = "windows") {
        &["rtlsdr.dll", "librtlsdr.dll"]
    } else if cfg!(target_os = "android") {
        // (next to the server in the app's native library folder)
        &["librtlsdr.so"]
    } else if cfg!(target_os = "macos") {
        &["librtlsdr.0.dylib", "librtlsdr.dylib", "/opt/homebrew/lib/librtlsdr.dylib", "/usr/local/lib/librtlsdr.dylib"]
    } else {
        &["librtlsdr.so.0", "librtlsdr.so", "/usr/local/lib/librtlsdr.so.0"]
    };
    // the library a package brings next to the program comes first (Linux and
    // macOS do not look there by themselves; distributions often have an old
    // one that does not know the RTL-SDR Blog V4)
    let own = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(names[0]))).filter(|p| !cfg!(windows) && p.exists());
    own.into_iter().map(|p| p.into_os_string()).chain(names.iter().map(|n| n.into())).collect()
}

/// The error with its cause ("LoadLibraryExW failed" alone does not say
/// whether the file or one of its DLLs is missing).
fn describe(e: &libloading::Error) -> String {
    let mut s = e.to_string();
    let mut cause = std::error::Error::source(e);
    while let Some(c) = cause {
        s += &format!(": {c}");
        cause = c.source();
    }
    s
}

fn load_api() -> Result<Api, String> {
    // Windows: the package brings rtlsdr.dll next to the program; started
    // from inside the zip (Explorer unpacks only the program) it is not there
    if cfg!(windows) {
        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_path_buf())) {
            if !dir.join("rtlsdr.dll").exists() {
                return Err(format!(
                    "rtlsdr.dll is not next to the program in {}: unpack the whole zip and start magicdab.exe from there",
                    dir.display()
                ));
            }
        }
    }
    // (the first error is that of the package's own library)
    let mut first_err = None;
    for name in library_names() {
        match unsafe { Library::new(&name) } {
            Ok(lib) => unsafe {
                macro_rules! sym {
                    ($n:expr) => {{
                        let s: Symbol<_> = lib.get($n).map_err(|e| e.to_string())?;
                        *s
                    }};
                }
                let set_bias_tee = lib.get(b"rtlsdr_set_bias_tee\0").ok().map(|s: Symbol<unsafe extern "C" fn(Dev, c_int) -> c_int>| *s);
                let open_fd = lib.get(b"rtlsdr_open_fd\0").ok().map(|s: Symbol<unsafe extern "C" fn(*mut Dev, c_int) -> c_int>| *s);
                type Strings = unsafe extern "C" fn(Dev, *mut c_char, *mut c_char, *mut c_char) -> c_int;
                let get_usb_strings = lib.get(b"rtlsdr_get_usb_strings\0").ok().map(|s: Symbol<Strings>| *s);
                let get_xtal_freq =
                    lib.get(b"rtlsdr_get_xtal_freq\0").ok().map(|s: Symbol<unsafe extern "C" fn(Dev, *mut u32, *mut u32) -> c_int>| *s);
                let get_tuner_type = lib.get(b"rtlsdr_get_tuner_type\0").ok().map(|s: Symbol<unsafe extern "C" fn(Dev) -> c_int>| *s);
                let set_tuner_bandwidth =
                    lib.get(b"rtlsdr_set_tuner_bandwidth\0").ok().map(|s: Symbol<unsafe extern "C" fn(Dev, u32) -> c_int>| *s);
                type GainExt = unsafe extern "C" fn(Dev, c_int, c_int, c_int) -> c_int;
                let set_tuner_gain_ext = lib.get(b"rtlsdr_set_tuner_gain_ext\0").ok().map(|s: Symbol<GainExt>| *s);
                let api = Api {
                    get_device_count: sym!(b"rtlsdr_get_device_count\0"),
                    get_device_name: sym!(b"rtlsdr_get_device_name\0"),
                    get_device_usb_strings: sym!(b"rtlsdr_get_device_usb_strings\0"),
                    open: sym!(b"rtlsdr_open\0"),
                    close: sym!(b"rtlsdr_close\0"),
                    set_center_freq: sym!(b"rtlsdr_set_center_freq\0"),
                    set_freq_correction: sym!(b"rtlsdr_set_freq_correction\0"),
                    get_tuner_gains: sym!(b"rtlsdr_get_tuner_gains\0"),
                    set_tuner_gain: sym!(b"rtlsdr_set_tuner_gain\0"),
                    set_tuner_gain_mode: sym!(b"rtlsdr_set_tuner_gain_mode\0"),
                    set_sample_rate: sym!(b"rtlsdr_set_sample_rate\0"),
                    set_agc_mode: sym!(b"rtlsdr_set_agc_mode\0"),
                    reset_buffer: sym!(b"rtlsdr_reset_buffer\0"),
                    read_async: sym!(b"rtlsdr_read_async\0"),
                    cancel_async: sym!(b"rtlsdr_cancel_async\0"),
                    set_bias_tee,
                    open_fd,
                    get_usb_strings,
                    get_xtal_freq,
                    get_tuner_type,
                    set_tuner_bandwidth,
                    set_tuner_gain_ext,
                    name: name.to_string_lossy().into_owned(),
                    _lib: lib,
                };
                return Ok(api);
            },
            Err(e) => {
                first_err.get_or_insert_with(|| format!("{}: {}", name.to_string_lossy(), describe(&e)));
            }
        }
    }
    Err(format!("librtlsdr not found ({})", first_err.unwrap_or_default()))
}

fn api() -> Result<&'static Api, String> {
    use std::sync::OnceLock;
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(load_api).as_ref().map_err(|e| e.clone())
}

/// The stick of `index` reset on USB, a port reset as if it was unplugged: for a
/// stick that takes its settings but sends no samples even after being opened
/// again (a cheap one did so after a few hundred openings, until it was
/// unplugged). Found in sysfs by its USB strings; of two alike it is not known
/// which one it is, and nothing is done.
#[cfg(target_os = "linux")]
fn usb_reset(index: u32) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    let api = api()?;
    let (mut m, mut p, mut s) = ([0 as c_char; 256], [0 as c_char; 256], [0 as c_char; 256]);
    let r = unsafe { (api.get_device_usb_strings)(index, m.as_mut_ptr(), p.as_mut_ptr(), s.as_mut_ptr()) };
    let text = |b: &[c_char]| unsafe { CStr::from_ptr(b.as_ptr()) }.to_string_lossy().trim().to_string();
    let (m, p, s) = (text(&m), text(&p), text(&s));
    if r != 0 || p.is_empty() {
        return Err(format!("no USB strings of device #{index}"));
    }
    let read = |d: &std::path::Path, f: &str| std::fs::read_to_string(d.join(f)).map(|v| v.trim().to_string()).unwrap_or_default();
    let found: Vec<std::path::PathBuf> = std::fs::read_dir("/sys/bus/usb/devices")
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .filter(|d| read(d, "product") == p && read(d, "manufacturer") == m && read(d, "serial") == s)
        .collect();
    let [dev] = found.as_slice() else {
        return Err(format!("{} sticks with the USB strings of device #{index}", found.len()));
    };
    let bus: u32 = read(dev, "busnum").parse().map_err(|_| "no bus number")?;
    let num: u32 = read(dev, "devnum").parse().map_err(|_| "no device number")?;
    let node = format!("/dev/bus/usb/{bus:03}/{num:03}");
    let f = std::fs::OpenOptions::new().write(true).open(&node).map_err(|e| format!("{node}: {e}"))?;
    // USBDEVFS_RESET, _IO('U', 20)
    const USBDEVFS_RESET: u32 = 0x5514;
    if unsafe { libc::ioctl(f.as_raw_fd(), USBDEVFS_RESET as _, 0) } < 0 {
        return Err(format!("{node}: {}", std::io::Error::last_os_error()));
    }
    log::info!("RTL-SDR #{index} reset on USB ({node})");
    Ok(())
}

pub fn list_devices() -> Vec<String> {
    if cfg!(target_os = "android") {
        // (the server sees no USB devices there: the app lists them)
        return crate::android_usb::list();
    }
    let Ok(api) = api() else { return Vec::new() };
    let n = unsafe { (api.get_device_count)() };
    (0..n)
        .map(|i| unsafe {
            let mut m = [0 as c_char; 256];
            let mut p = [0 as c_char; 256];
            let mut s = [0 as c_char; 256];
            (api.get_device_usb_strings)(i, m.as_mut_ptr(), p.as_mut_ptr(), s.as_mut_ptr());
            let name = CStr::from_ptr((api.get_device_name)(i)).to_string_lossy();
            format!(
                "{}: {} {} SN:{} ({})",
                i,
                CStr::from_ptr(m.as_ptr()).to_string_lossy(),
                CStr::from_ptr(p.as_ptr()).to_string_lossy(),
                CStr::from_ptr(s.as_ptr()).to_string_lossy(),
                name
            )
        })
        .collect()
}

/// An RTL-SDR Blog V4 the library does not know (librtlsdr before 2.0.1): it
/// takes the stick for a plain R828D with a 16 MHz crystal (the V4 has 28.8
/// MHz), so it tunes 1.8 times too high on the wrong input and hears nothing.
fn v4_unknown_to_library(manufacturer: &str, product: &str, tuner_xtal: u32) -> bool {
    manufacturer == "RTLSDRBlog" && product == "Blog V4" && tuner_xtal < 20_000_000
}

/// Maker and model the open stick reports; the plain sticks say only
/// "Realtek RTL2838UHIDIR", a name nobody knows them by.
fn stick_model(api: &Api, dev: Dev) -> Option<String> {
    let strings = api.get_usb_strings?;
    let mut m = [0 as c_char; 256];
    let mut p = [0 as c_char; 256];
    let mut s = [0 as c_char; 256];
    if unsafe { strings(dev, m.as_mut_ptr(), p.as_mut_ptr(), s.as_mut_ptr()) } != 0 {
        return None;
    }
    let (m, p) = unsafe { (CStr::from_ptr(m.as_ptr()).to_string_lossy(), CStr::from_ptr(p.as_ptr()).to_string_lossy()) };
    model_of(m.trim(), p.trim())
}

fn model_of(maker: &str, product: &str) -> Option<String> {
    if product.is_empty() || product.starts_with("RTL283") {
        return Some("RTL-SDR".into());
    }
    // (the RTL-SDR Blog sticks: "RTLSDRBlog" "Blog V4")
    let maker = if maker == "RTLSDRBlog" { "RTL-SDR" } else { maker };
    Some(format!("{maker} {product}").trim().to_string())
}

/// The tuner crystal of an RTL-SDR Blog V4 the library does not know.
fn v4_wrong_crystal(api: &Api, dev: Dev) -> Option<u32> {
    let (strings, xtal) = (api.get_usb_strings?, api.get_xtal_freq?);
    let mut m = [0 as c_char; 256];
    let mut p = [0 as c_char; 256];
    let mut s = [0 as c_char; 256];
    let (mut rtl, mut tuner) = (0u32, 0u32);
    unsafe {
        if strings(dev, m.as_mut_ptr(), p.as_mut_ptr(), s.as_mut_ptr()) != 0 || xtal(dev, &mut rtl, &mut tuner) != 0 {
            return None;
        }
        let (m, p) = (CStr::from_ptr(m.as_ptr()).to_string_lossy(), CStr::from_ptr(p.as_ptr()).to_string_lossy());
        v4_unknown_to_library(m.trim(), p.trim(), tuner).then_some(tuner)
    }
}

struct DevPtr(Dev);
unsafe impl Send for DevPtr {}
unsafe impl Sync for DevPtr {}

struct Shared {
    dev: DevPtr,
    /// librtlsdr is not thread safe: all control transfers are serialised.
    ctrl: Mutex<()>,
    callback: SampleCallback,
    agc: Mutex<SoftAgc>,
    gains: Vec<i32>,
    gain_index: AtomicUsize,
    /// Highest gain index the software AGC may use.
    gain_ceiling: AtomicUsize,
    /// Gain index requested by the AGC (usize::MAX = none). Control transfers
    /// are not possible from the USB callback (libusb returns BUSY for nested
    /// event handling), the gain thread applies the request.
    gain_request: AtomicUsize,
    /// LNA and mixer indices of each table gain, if the tuner can be set by
    /// stage (r82xx): then the stages after the LNA are boosted when the
    /// ceiling stops the table and the level is still low.
    stages: Option<Vec<(usize, usize)>>,
    /// The boost (r82xx::boost_stages) set, and the one the AGC asks for
    /// (usize::MAX = none).
    boost: AtomicUsize,
    boost_request: AtomicUsize,
    stop: AtomicBool,
    /// The USB read loop runs (it ends when the stick is unplugged or reset).
    running: AtomicBool,
    software_agc: AtomicBool,
    samples: Mutex<Vec<num_complex::Complex32>>,
    /// Copy of the USB buffer: librtlsdr's zero-copy buffers can be uncached
    /// memory (Raspberry Pi), where every single byte read is slow.
    raw: Mutex<Vec<u8>>,
    level: Level,
    /// Samples the USB stream brought against the time (`RateWatch`).
    rate: Mutex<RateWatch>,
}

/// Samples lost on USB, before anything of ours sees them: the stick's buffer
/// runs over when the read loop is held up (a busy computer, a virtual
/// machine's processor taken away, a weak USB port), and librtlsdr says
/// nothing. The samples counted against the time tell it: a frame of DAB
/// moved by the loss is lost to the receiver until it finds the frame again.
#[derive(Default)]
struct RateWatch {
    since: Option<std::time::Instant>,
    samples: u64,
    logged: Option<std::time::Instant>,
}

/// The window the samples are counted over, and the share missing (with at
/// least 10 ms of them) that is logged: the USB buffers come in 16 ms, a
/// clock is off by tens of ppm.
const RATE_WINDOW_S: f64 = 10.0;
const RATE_MISSING: f64 = 0.005;

/// The share of the samples of `seconds` at SAMPLE_RATE missing from `samples`.
fn missing_share(seconds: f64, samples: u64) -> f64 {
    let expected = seconds * SAMPLE_RATE as f64;
    if expected <= 0.0 {
        return 0.0;
    }
    ((expected - samples as f64) / expected).max(0.0)
}

impl RateWatch {
    fn count(&mut self, samples: u64) {
        let Some(since) = self.since else {
            // (from the first buffer on: the stream's start is not a loss)
            self.since = Some(std::time::Instant::now());
            return;
        };
        self.samples += samples;
        let secs = since.elapsed().as_secs_f64();
        if secs < RATE_WINDOW_S {
            return;
        }
        let share = missing_share(secs, self.samples);
        let missing_ms = share * secs * 1000.0;
        if share >= RATE_MISSING && missing_ms >= 10.0 && self.logged.is_none_or(|t| t.elapsed().as_secs() >= 60) {
            self.logged = Some(std::time::Instant::now());
            log::warn!(
                "RTL-SDR: {:.1} % of the samples missing in the last {secs:.0} s (about {missing_ms:.0} ms): the USB stream lost data (a busy computer or USB port)",
                share * 100.0
            );
        }
        self.since = Some(std::time::Instant::now());
        self.samples = 0;
    }
}

impl Shared {
    /// Set the tuner gain (caller must not be the USB callback).
    fn set_gain_index(&self, api: &Api, i: usize) {
        let boost = self.boost.load(Ordering::Relaxed);
        self.set_gain(api, i, boost);
    }

    /// Set a table gain with a boost of the stages after the LNA (0: as the
    /// table has it). Caller must not be the USB callback.
    fn set_gain(&self, api: &Api, i: usize, boost: usize) {
        let Some(&g) = self.gains.get(i) else { return };
        let _g = self.ctrl.lock().unwrap();
        let r = unsafe { self.set_gain_locked(api, i, g, boost) };
        if r == 0 {
            self.gain_index.store(i, Ordering::Relaxed);
            self.boost.store(boost, Ordering::Relaxed);
        } else {
            log::warn!("RTL-SDR: setting the gain {g} (boost {boost}) failed ({r})");
        }
    }

    /// (with `ctrl` held) By stage where the tuner has them, always: the
    /// librtlsdr/librtlsdr fork keeps the VGA of the last call otherwise.
    unsafe fn set_gain_locked(&self, api: &Api, i: usize, g: i32, boost: usize) -> c_int {
        match (&self.stages, api.set_tuner_gain_ext) {
            (Some(stages), Some(ext)) => {
                let (lna, mix) = stages[i];
                let (mix, vga) = crate::r82xx::boost_stages(mix, boost.min(crate::r82xx::boost_max(mix)));
                ext(self.dev.0, lna as c_int, mix as c_int, vga as c_int)
            }
            _ => (api.set_tuner_gain)(self.dev.0, g),
        }
    }

    /// The boost that can be added at table gain `i` (0 without stages).
    fn boost_max(&self, i: usize) -> usize {
        self.stages.as_ref().and_then(|s| s.get(i)).map(|&(_, mix)| crate::r82xx::boost_max(mix)).unwrap_or(0)
    }

    /// What a boost adds at table gain `i` (tenths of dB).
    fn boost_gain(&self, i: usize, boost: usize) -> i32 {
        self.stages.as_ref().and_then(|s| s.get(i)).map(|&(_, mix)| crate::r82xx::boost_gain(mix, boost)).unwrap_or(0)
    }
}

pub struct RtlSdr {
    index: u32,
    ppm: i32,
    bias_tee: bool,
    /// The tuner's filter in Hz, 0: librtlsdr's (DeviceConfig::RtlSdr).
    bandwidth: u32,
    shared: Option<Arc<Shared>>,
    thread: Option<JoinHandle<()>>,
    gain_thread: Option<JoinHandle<()>>,
    /// Gain ceiling set by the server (kept across restarts of the device).
    ceiling: Option<usize>,
    frequency: u32,
    mode: GainMode,
    error: Option<String>,
    /// The stick will hear nothing (DeviceStatus::warning).
    warning: Option<String>,
    name: String,
    /// Maker and model from the stick, and its tuner chip (DeviceStatus).
    model: Option<String>,
    tuner: Option<String>,
    /// Android: the device opened by the app (open while librtlsdr uses it).
    usb_fd: Option<crate::android_usb::UsbFd>,
}

impl RtlSdr {
    pub fn new(index: u32, ppm: i32, bias_tee: bool, bandwidth: u32) -> Self {
        RtlSdr {
            index,
            ppm,
            bias_tee,
            bandwidth,
            shared: None,
            thread: None,
            gain_thread: None,
            ceiling: None,
            frequency: 0,
            mode: GainMode::Software,
            error: None,
            warning: None,
            name: String::new(),
            model: None,
            tuner: None,
            usb_fd: None,
        }
    }

    fn apply_gain(&self) {
        let (Some(sh), Ok(api)) = (&self.shared, api()) else { return };
        let _g = sh.ctrl.lock().unwrap();
        unsafe {
            match &self.mode {
                GainMode::Hardware => {
                    sh.software_agc.store(false, Ordering::Relaxed);
                    // (the boost was the software control's)
                    sh.boost.store(0, Ordering::Relaxed);
                    (api.set_tuner_gain_mode)(sh.dev.0, 0);
                    (api.set_agc_mode)(sh.dev.0, 1);
                }
                GainMode::Software => {
                    sh.software_agc.store(true, Ordering::Relaxed);
                    (api.set_agc_mode)(sh.dev.0, 0);
                    (api.set_tuner_gain_mode)(sh.dev.0, 1);
                    let i = sh
                        .gain_index
                        .load(Ordering::Relaxed)
                        .min(sh.gain_ceiling.load(Ordering::Relaxed))
                        .min(sh.gains.len().saturating_sub(1));
                    if let Some(&g) = sh.gains.get(i) {
                        let boost = sh.boost.load(Ordering::Relaxed);
                        if sh.set_gain_locked(api, i, g, boost) == 0 {
                            sh.gain_index.store(i, Ordering::Relaxed);
                        }
                    }
                }
                GainMode::Manual { index } => {
                    sh.software_agc.store(false, Ordering::Relaxed);
                    (api.set_agc_mode)(sh.dev.0, 0);
                    (api.set_tuner_gain_mode)(sh.dev.0, 1);
                    let i = (*index).min(sh.gains.len().saturating_sub(1));
                    sh.gain_index.store(i, Ordering::Relaxed);
                    // (the gain of the table as chosen, no boost)
                    sh.boost.store(0, Ordering::Relaxed);
                    if let Some(&g) = sh.gains.get(i) {
                        sh.set_gain_locked(api, i, g, 0);
                    }
                }
            }
        }
    }
}

unsafe extern "C" fn read_cb(buf: *mut u8, len: u32, ctx: *mut c_void) {
    let sh = &*(ctx as *const Shared);
    // one bulk copy, then the conversion and the AGC read the copy (on a
    // Raspberry Pi 3 reading the zero-copy buffer byte by byte took most of a core)
    let mut raw = sh.raw.lock().unwrap();
    raw.clear();
    raw.extend_from_slice(std::slice::from_raw_parts(buf, len as usize));
    let data: &[u8] = &raw;
    sh.rate.lock().unwrap().count(len as u64 / 2);
    {
        let mut samples = sh.samples.lock().unwrap();
        convert_u8(data, &mut samples);
        (sh.callback)(&samples);
    }
    let i = sh.gain_index.load(Ordering::Relaxed);
    let boost = sh.boost.load(Ordering::Relaxed);
    let ceiling = sh.gain_ceiling.load(Ordering::Relaxed);
    let software = sh.software_agc.load(Ordering::Relaxed);
    // At the ceiling the next step up is a boost of the stages after the LNA.
    let boosting = software && i >= ceiling.min(sh.gains.len().saturating_sub(1)) && boost < sh.boost_max(i);
    let up_ratio = if boosting {
        10f32.powf((sh.boost_gain(i, boost + 1) - sh.boost_gain(i, boost)) as f32 / 100.0)
    } else {
        match (sh.gains.get(i), sh.gains.get(i + 1)) {
            (Some(&a), Some(&b)) => 10f32.powf((b - a) as f32 / 100.0),
            _ => 1.0,
        }
    };
    let mut agc = sh.agc.lock().unwrap();
    agc.feed(data);
    let windows = agc.windows;
    let action = agc.evaluate(up_ratio);
    if agc.windows != windows {
        // (the level as the table gain alone would give it: what the gain
        // seeker and the RF level go by)
        let boosted = 10f32.powf(sh.boost_gain(i, boost) as f32 / 100.0);
        sh.level.evaluated(i, agc.mean_power / boosted);
    }
    drop(agc);
    if software {
        match action {
            AgcAction::Up if boosting => sh.boost_request.store(boost + 1, Ordering::Relaxed),
            // (down: the boost goes first)
            AgcAction::Down if boost > 0 => sh.boost_request.store(boost - 1, Ordering::Relaxed),
            AgcAction::DownBy(n) if boost > 0 => sh.boost_request.store(boost.saturating_sub(n), Ordering::Relaxed),
            _ => {
                if let Some(n) = next_index(action, i, ceiling, sh.gains.len()) {
                    sh.gain_request.store(n, Ordering::Relaxed);
                }
            }
        }
    }
}

/// Applies gain changes requested by the software AGC.
fn gain_thread(sh: Arc<Shared>) {
    let Ok(api) = api() else { return };
    while !sh.stop.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(40));
        let n = sh.gain_request.swap(usize::MAX, Ordering::Relaxed);
        if n != usize::MAX && sh.software_agc.load(Ordering::Relaxed) && n != sh.gain_index.load(Ordering::Relaxed) {
            sh.set_gain_index(api, n);
        }
        let b = sh.boost_request.swap(usize::MAX, Ordering::Relaxed);
        if b != usize::MAX && sh.software_agc.load(Ordering::Relaxed) && b != sh.boost.load(Ordering::Relaxed) {
            sh.set_gain(api, sh.gain_index.load(Ordering::Relaxed), b);
        }
    }
}

impl InputDevice for RtlSdr {
    fn status(&self) -> DeviceStatus {
        let (gains, gi, level, boost_db) = match &self.shared {
            Some(sh) => {
                let i = sh.gain_index.load(Ordering::Relaxed);
                (
                    sh.gains.iter().map(|&g| g as f32 / 10.0).collect::<Vec<_>>(),
                    Some(i),
                    sh.level.load(),
                    sh.boost_gain(i, sh.boost.load(Ordering::Relaxed)) as f32 / 10.0,
                )
            }
            None => (Vec::new(), None, None, 0.0),
        };
        // (with the boost of the stages after the LNA)
        let gain_db = gi.and_then(|i| gains.get(i).copied()).map(|g| g + boost_db);
        // (the gain the tuner's own AGC uses is not known)
        let level = level.filter(|_| !matches!(self.mode, GainMode::Hardware));
        let rf_level = level.and_then(|(i, power)| gains.get(i).map(|&g| crate::estimate_rf_level(g, power)));
        let gain_room = level.filter(|&(i, _)| Some(i) == gi).map(|(_, power)| room_db(power));
        DeviceStatus {
            kind: "rtlsdr".into(),
            name: self.name.clone(),
            connected: self.shared.as_ref().is_some_and(|sh| sh.running.load(Ordering::Relaxed)),
            frequency: self.frequency,
            gain_db: if matches!(self.mode, GainMode::Hardware) { None } else { gain_db },
            gain_index: gi,
            gains,
            rf_level,
            gain_room,
            error: self.error.clone(),
            warning: self.warning.clone(),
            model: self.model.clone(),
            tuner: self.tuner.clone(),
            headerless: false,
            position: None,
            duration: None,
            ..Default::default()
        }
    }

    fn start(&mut self, frequency: u32, callback: SampleCallback) -> Result<(), String> {
        self.stop();
        self.warning = None;
        (self.model, self.tuner) = (None, None);
        let api = api().inspect_err(|e| {
            self.error = Some(e.clone());
        })?;
        let mut dev: Dev = std::ptr::null_mut();
        let r = if cfg!(target_os = "android") {
            // the app opens the stick (android_usb.rs)
            let fd = crate::android_usb::request_fd().inspect_err(|e| self.error = Some(e.clone()))?;
            let open_fd = api.open_fd.ok_or("librtlsdr without rtlsdr_open_fd")?;
            let r = unsafe { open_fd(&mut dev, crate::android_usb::raw(&fd)) };
            self.usb_fd = Some(fd);
            r
        } else {
            unsafe { (api.open)(&mut dev, self.index) }
        };
        if r < 0 || dev.is_null() {
            self.usb_fd = None;
            // (libusb's codes: what the admin can do about them)
            let why = match r {
                -3 if cfg!(windows) => {
                    ": no access, another program uses the stick (a second MagicDAB, an SDR program) or it has no WinUSB driver (Zadig)"
                }
                -3 => ": no access, another program uses the stick or the user may not open it (udev rule, plugdev group)",
                -6 => ": busy, another program uses the stick",
                -1 => ": no stick found (plugged in?)",
                -4 | -5 => ": the stick is gone (unplugged?)",
                -12 => ": no driver for the stick (Windows: WinUSB with Zadig)",
                _ => "",
            };
            let e = format!("cannot open RTL-SDR device #{} (error {r}){why}", self.index);
            self.error = Some(e.clone());
            return Err(e);
        }
        self.name = list_devices().get(self.index as usize).cloned().unwrap_or_else(|| "RTL-SDR".into());
        self.model = stick_model(api, dev);
        self.tuner = api.get_tuner_type.and_then(|f| crate::rtl_tuner_name(unsafe { f(dev) } as i64));
        self.warning = v4_wrong_crystal(api, dev).map(|xtal| {
            log::warn!(
                "RTL-SDR Blog V4 with a librtlsdr that does not know it ({}: tuner crystal {} MHz instead of 28.8): it tunes 1.8 times too high \
                 and hears nothing; it needs librtlsdr 2.0.1 or newer, put next to the program or from the MagicDAB packages",
                api.name,
                xtal as f64 / 1e6
            );
            "v4_library".to_string()
        });
        let gains = unsafe {
            let n = (api.get_tuner_gains)(dev, std::ptr::null_mut());
            let mut v = vec![0 as c_int; n.max(0) as usize];
            if n > 0 {
                (api.get_tuner_gains)(dev, v.as_mut_ptr());
            }
            v
        };
        unsafe {
            (api.set_sample_rate)(dev, SAMPLE_RATE);
            if self.ppm != 0 {
                (api.set_freq_correction)(dev, self.ppm);
            }
            if let Some(bt) = api.set_bias_tee {
                bt(dev, self.bias_tee as c_int);
            }
            (api.set_center_freq)(dev, frequency);
            // (after the frequency: librtlsdr moves the IF with the filter and
            // tunes again to the frequency it has)
            if self.bandwidth > 0 {
                set_bandwidth(api, dev, self.bandwidth);
            }
            (api.reset_buffer)(dev);
        }
        let start_index = default_gain_index(&gains);
        let ceiling = self.ceiling.unwrap_or(start_index);
        let tuner_type = api.get_tuner_type.map(|f| unsafe { f(dev) }).unwrap_or(0);
        let stages = (api.set_tuner_gain_ext.is_some() && crate::r82xx::has_stages(tuner_type))
            .then(|| gains.iter().map(|&g| crate::r82xx::table_stages(g)).collect::<Vec<_>>());
        if stages.is_some() {
            log::info!("RTL-SDR: gain by stage (LNA, mixer, VGA): the stages after the LNA raised at the ceiling");
        }
        let shared = Arc::new(Shared {
            dev: DevPtr(dev),
            ctrl: Mutex::new(()),
            callback,
            agc: Mutex::new(SoftAgc::new()),
            gains,
            gain_index: AtomicUsize::new(start_index.min(ceiling)),
            gain_ceiling: AtomicUsize::new(ceiling),
            gain_request: AtomicUsize::new(usize::MAX),
            stages,
            boost: AtomicUsize::new(0),
            boost_request: AtomicUsize::new(usize::MAX),
            stop: AtomicBool::new(false),
            running: AtomicBool::new(true),
            software_agc: AtomicBool::new(true),
            samples: Mutex::new(Vec::new()),
            raw: Mutex::new(Vec::new()),
            level: Level::default(),
            rate: Mutex::new(RateWatch::default()),
        });
        self.shared = Some(shared.clone());
        self.frequency = frequency;
        self.apply_gain();
        {
            let sh = shared.clone();
            self.gain_thread = std::thread::Builder::new().name("rtlsdr-gain".into()).spawn(move || gain_thread(sh)).ok();
        }
        let ctx = Arc::into_raw(shared) as usize;
        self.thread = Some(
            std::thread::Builder::new()
                .name("rtlsdr".into())
                .spawn(move || unsafe {
                    let sh = Arc::from_raw(ctx as *const Shared);
                    let r = (api.read_async)(sh.dev.0, read_cb, ctx as *mut c_void, 15, 65536);
                    sh.running.store(false, Ordering::Relaxed);
                    if !sh.stop.load(Ordering::Relaxed) {
                        log::warn!("RTL-SDR: the USB stream ended (rtlsdr_read_async returned {r}), stick unplugged or reset?");
                    }
                    drop(sh);
                })
                .map_err(|e| e.to_string())?,
        );
        self.error = None;
        Ok(())
    }

    fn tune(&mut self, frequency: u32) -> Result<(), String> {
        let (Some(sh), Ok(api)) = (&self.shared, api()) else { return Err("device not open".into()) };
        let r = {
            let _g = sh.ctrl.lock().unwrap();
            unsafe { (api.set_center_freq)(sh.dev.0, frequency) }
        };
        if r < 0 {
            return Err(format!("set_center_freq failed ({r})"));
        }
        sh.level.restart();
        sh.agc.lock().unwrap().new_channel();
        // (another multiplex, maybe a strong one: the boost starts again from none;
        // a gain set while the tuner's own AGC has it would take it from the AGC)
        if sh.software_agc.load(Ordering::Relaxed) && sh.boost.load(Ordering::Relaxed) > 0 {
            sh.boost_request.store(usize::MAX, Ordering::Relaxed);
            sh.set_gain(api, sh.gain_index.load(Ordering::Relaxed), 0);
        }
        self.frequency = frequency;
        Ok(())
    }

    fn stop(&mut self) {
        let Some(sh) = self.shared.take() else { return };
        sh.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.gain_thread.take() {
            let _ = t.join();
        }
        if let Ok(api) = api() {
            unsafe { (api.cancel_async)(sh.dev.0) };
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            unsafe { (api.close)(sh.dev.0) };
        }
        self.usb_fd = None;
    }

    fn reset_usb(&mut self) -> Result<(), String> {
        self.stop();
        #[cfg(target_os = "linux")]
        {
            usb_reset(self.index)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err("not on this system".into())
        }
    }

    fn set_gain_mode(&mut self, mode: GainMode) {
        self.mode = mode;
        self.apply_gain();
    }

    fn set_gain_ceiling(&mut self, index: Option<usize>, jump: bool) {
        self.ceiling = index;
        let (Some(sh), Ok(api)) = (&self.shared, api()) else { return };
        let c = index.unwrap_or_else(|| default_gain_index(&sh.gains)).min(sh.gains.len().saturating_sub(1));
        sh.gain_ceiling.store(c, Ordering::Relaxed);
        let i = sh.gain_index.load(Ordering::Relaxed);
        // going straight up to a ceiling the signal level does not allow would
        // overload the tuner until the AGC walks the gain back down
        if sh.software_agc.load(Ordering::Relaxed) && (i > c || (jump && i != c)) {
            sh.gain_request.store(usize::MAX, Ordering::Relaxed);
            // (up: the boost made up for the low gain, on top of a high one it
            // would overload the ADC)
            let boost = if i < c { 0 } else { sh.boost.load(Ordering::Relaxed) };
            sh.boost_request.store(usize::MAX, Ordering::Relaxed);
            sh.set_gain(api, c, boost);
        }
    }

    fn set_ppm(&mut self, ppm: i32) {
        self.ppm = ppm;
        if let (Some(sh), Ok(api)) = (&self.shared, api()) {
            let _g = sh.ctrl.lock().unwrap();
            unsafe { (api.set_freq_correction)(sh.dev.0, ppm) };
        }
    }

    fn set_bandwidth(&mut self, hz: u32) {
        self.bandwidth = hz;
        if let (Some(sh), Ok(api)) = (&self.shared, api()) {
            let _g = sh.ctrl.lock().unwrap();
            // (0 = the filter librtlsdr takes for the sample rate)
            set_bandwidth(api, sh.dev.0, hz);
        }
    }
}

/// The tuner's filter: on an R820T/R828D 1.536 MHz takes its 1.55 MHz
/// low-pass, the IF moving to 1.525 MHz; 0 the default, 2.05 MHz at 2.048 MS/s.
fn set_bandwidth(api: &Api, dev: Dev, hz: u32) {
    let Some(f) = api.set_tuner_bandwidth else {
        log::warn!("RTL-SDR: {} has no rtlsdr_set_tuner_bandwidth, the tuner keeps its filter", api.name);
        return;
    };
    let r = unsafe { f(dev, hz) };
    if r != 0 {
        log::warn!("rtlsdr_set_tuner_bandwidth({hz}) failed ({r})");
    } else {
        log::info!(
            "RTL-SDR: tuner filter {}",
            if hz == 0 { "as for the sample rate".to_string() } else { format!("{:.3} MHz", hz as f64 / 1e6) }
        );
    }
}

impl Drop for RtlSdr {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {

    /// The share of samples missing against the time: none when they all
    /// came (or more, a clock a little fast), 1.6 % for 16 ms in a second.
    #[test]
    fn samples_missing_against_the_time() {
        assert_eq!(super::missing_share(10.0, 20_480_000), 0.0);
        assert_eq!(super::missing_share(10.0, 20_490_000), 0.0);
        let s = super::missing_share(1.0, 2_048_000 - 32_768);
        assert!((s - 0.016).abs() < 1e-6, "{s}");
    }

    use super::{model_of, v4_unknown_to_library};

    #[test]
    fn the_model_of_a_stick_is_short() {
        assert_eq!(model_of("RTLSDRBlog", "Blog V4").as_deref(), Some("RTL-SDR Blog V4"));
        assert_eq!(model_of("Realtek", "RTL2838UHIDIR").as_deref(), Some("RTL-SDR"));
        assert_eq!(model_of("", "").as_deref(), Some("RTL-SDR"));
        assert_eq!(model_of("NooElec", "NESDR SMArt v5").as_deref(), Some("NooElec NESDR SMArt v5"));
    }

    #[test]
    fn a_v4_tuned_with_a_16_mhz_crystal_is_reported() {
        assert!(v4_unknown_to_library("RTLSDRBlog", "Blog V4", 16_000_000));
        // (with the frequency correction applied)
        assert!(v4_unknown_to_library("RTLSDRBlog", "Blog V4", 16_000_480));
        assert!(!v4_unknown_to_library("RTLSDRBlog", "Blog V4", 28_800_000));
        // other R828D sticks have 16 MHz, the V4 Lite is another product
        assert!(!v4_unknown_to_library("Realtek", "RTL2838UHIDIR", 16_000_000));
        assert!(!v4_unknown_to_library("RTLSDRBlog", "Blog V4L", 16_000_000));
    }
}
