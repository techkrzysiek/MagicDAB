//! SoapySDR input (libSoapySDR 0.8 loaded at runtime, like librtlsdr): any
//! receiver with a SoapySDR module that is wide enough for DAB, among them
//! the SDRplay RSPs (with the SDRplay API, which MagicDAB neither links nor
//! ships) and the Airspy R2 and Mini.
//!
//! Sample rate: 2.048 MS/s when the driver lists it, else the lowest rate it
//! lists above that, converted to 2.048 MS/s here (resample.rs): an Airspy
//! runs at 2.5 or 3 MS/s. The rates listed are what counts: a driver may
//! take any rate asked for and say it runs at it while the receiver runs at
//! another.
//!
//! Gains: a table from the driver. SDRplay has no gains but gain reductions
//! (RFGR: the LNA state, IFGR: 20-59 dB), lower = more gain, so its table is
//! a path through both, from the lowest gain to the highest in 2 dB steps.
//! An Airspy gets its own linearity presets (LNA, mixer and VGA together);
//! other drivers get their overall gain range in 2 dB steps. The software
//! AGC and the server's per-channel gain optimiser walk the table as with an
//! RTL-SDR.
//!
//! SDRplay also needs: the DAB notch off (its driver turns it on, and it
//! takes most of Band III away), the FM notch on, and a lower setpoint of its
//! own IF AGC (the peaks of DAB's OFDM made the default one pump).
//!
//! A receiver that stops streaming gets its stream started again in place
//! (an Airspy stops after a single USB transfer that failed, and its driver
//! reads 0 samples from then on); only when that does not bring samples is it
//! given up and opened anew.
//!
//! A driver is native code that can take the whole program down (`guard`).

use crate::agc::{default_gain_index, next_index, room_db, Level, SoftAgc};
use crate::resample::{self, Resampler};
use crate::{DeviceStatus, GainMode, InputDevice, SampleCallback, SAMPLE_RATE};
use libloading::{Library, Symbol};
use num_complex::Complex32;
use std::ffi::{c_char, c_int, c_long, c_longlong, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

const SOAPY_SDR_RX: c_int = 1;
const SOAPY_SDR_TIMEOUT: c_int = -1;
const SOAPY_SDR_OVERFLOW: c_int = -4;

type Dev = *mut c_void;
type Stream = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Range {
    minimum: f64,
    maximum: f64,
    step: f64,
}

#[repr(C)]
struct Kwargs {
    size: usize,
    keys: *mut *mut c_char,
    vals: *mut *mut c_char,
}

struct Api {
    _lib: Library,
    abi_version: unsafe extern "C" fn() -> *const c_char,
    last_error: unsafe extern "C" fn() -> *const c_char,
    free: unsafe extern "C" fn(*mut c_void),
    enumerate: unsafe extern "C" fn(*const c_char, *mut usize) -> *mut Kwargs,
    kwargs_list_clear: unsafe extern "C" fn(*mut Kwargs, usize),
    make: unsafe extern "C" fn(*const c_char) -> Dev,
    unmake: unsafe extern "C" fn(Dev) -> c_int,
    driver_key: unsafe extern "C" fn(Dev) -> *mut c_char,
    hardware_key: unsafe extern "C" fn(Dev) -> *mut c_char,
    set_sample_rate: unsafe extern "C" fn(Dev, c_int, usize, f64) -> c_int,
    get_sample_rate: unsafe extern "C" fn(Dev, c_int, usize) -> f64,
    get_sample_rate_range: Option<unsafe extern "C" fn(Dev, c_int, usize, *mut usize) -> *mut Range>,
    list_sample_rates: Option<unsafe extern "C" fn(Dev, c_int, usize, *mut usize) -> *mut f64>,
    set_bandwidth: unsafe extern "C" fn(Dev, c_int, usize, f64) -> c_int,
    set_frequency: unsafe extern "C" fn(Dev, c_int, usize, f64, *const Kwargs) -> c_int,
    set_frequency_correction: Option<unsafe extern "C" fn(Dev, c_int, usize, f64) -> c_int>,
    list_gains: unsafe extern "C" fn(Dev, c_int, usize, *mut usize) -> *mut *mut c_char,
    strings_clear: unsafe extern "C" fn(*mut *mut *mut c_char, usize),
    get_gain_range: unsafe extern "C" fn(Dev, c_int, usize) -> Range,
    get_gain_element_range: unsafe extern "C" fn(Dev, c_int, usize, *const c_char) -> Range,
    set_gain: unsafe extern "C" fn(Dev, c_int, usize, f64) -> c_int,
    set_gain_element: unsafe extern "C" fn(Dev, c_int, usize, *const c_char, f64) -> c_int,
    set_gain_mode: unsafe extern "C" fn(Dev, c_int, usize, bool) -> c_int,
    set_dc_offset_mode: Option<unsafe extern "C" fn(Dev, c_int, usize, bool) -> c_int>,
    write_setting: unsafe extern "C" fn(Dev, *const c_char, *const c_char) -> c_int,
    list_antennas: unsafe extern "C" fn(Dev, c_int, usize, *mut usize) -> *mut *mut c_char,
    set_antenna: unsafe extern "C" fn(Dev, c_int, usize, *const c_char) -> c_int,
    get_antenna: unsafe extern "C" fn(Dev, c_int, usize) -> *mut c_char,
    setup_stream: unsafe extern "C" fn(Dev, c_int, *const c_char, *const usize, usize, *const Kwargs) -> Stream,
    close_stream: unsafe extern "C" fn(Dev, Stream) -> c_int,
    activate_stream: unsafe extern "C" fn(Dev, Stream, c_int, c_longlong, usize) -> c_int,
    deactivate_stream: unsafe extern "C" fn(Dev, Stream, c_int, c_longlong) -> c_int,
    read_stream: unsafe extern "C" fn(Dev, Stream, *const *mut c_void, usize, *mut c_int, *mut c_longlong, c_long) -> c_int,
}

unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn library_names() -> &'static [&'static str] {
    if cfg!(target_os = "windows") {
        // (PothosSDR or radioconda put it on the PATH)
        &["SoapySDR.dll", "libSoapySDR.dll"]
    } else if cfg!(target_os = "macos") {
        &["libSoapySDR.0.8.dylib", "libSoapySDR.dylib", "/opt/homebrew/lib/libSoapySDR.0.8.dylib", "/usr/local/lib/libSoapySDR.0.8.dylib"]
    } else {
        &["libSoapySDR.so.0.8", "libSoapySDR.so", "/usr/local/lib/libSoapySDR.so.0.8"]
    }
}

fn load_api() -> Result<Api, String> {
    let mut why = Vec::new();
    for name in library_names() {
        let lib = match unsafe { Library::new(name) } {
            Ok(l) => l,
            Err(e) => {
                why.push(format!("{name}: {e}"));
                continue;
            }
        };
        let api = unsafe {
            macro_rules! sym {
                ($n:expr) => {{
                    let s: Symbol<_> = lib.get($n).map_err(|e| format!("{name}: {e}"))?;
                    *s
                }};
            }
            macro_rules! opt {
                ($n:expr) => {
                    lib.get($n).ok().map(|s: Symbol<_>| *s)
                };
            }
            Api {
                abi_version: sym!(b"SoapySDR_getABIVersion\0"),
                last_error: sym!(b"SoapySDRDevice_lastError\0"),
                free: sym!(b"SoapySDR_free\0"),
                enumerate: sym!(b"SoapySDRDevice_enumerateStrArgs\0"),
                kwargs_list_clear: sym!(b"SoapySDRKwargsList_clear\0"),
                make: sym!(b"SoapySDRDevice_makeStrArgs\0"),
                unmake: sym!(b"SoapySDRDevice_unmake\0"),
                driver_key: sym!(b"SoapySDRDevice_getDriverKey\0"),
                hardware_key: sym!(b"SoapySDRDevice_getHardwareKey\0"),
                set_sample_rate: sym!(b"SoapySDRDevice_setSampleRate\0"),
                get_sample_rate: sym!(b"SoapySDRDevice_getSampleRate\0"),
                get_sample_rate_range: opt!(b"SoapySDRDevice_getSampleRateRange\0"),
                list_sample_rates: opt!(b"SoapySDRDevice_listSampleRates\0"),
                set_bandwidth: sym!(b"SoapySDRDevice_setBandwidth\0"),
                set_frequency: sym!(b"SoapySDRDevice_setFrequency\0"),
                set_frequency_correction: opt!(b"SoapySDRDevice_setFrequencyCorrection\0"),
                list_gains: sym!(b"SoapySDRDevice_listGains\0"),
                strings_clear: sym!(b"SoapySDRStrings_clear\0"),
                get_gain_range: sym!(b"SoapySDRDevice_getGainRange\0"),
                get_gain_element_range: sym!(b"SoapySDRDevice_getGainElementRange\0"),
                set_gain: sym!(b"SoapySDRDevice_setGain\0"),
                set_gain_element: sym!(b"SoapySDRDevice_setGainElement\0"),
                set_gain_mode: sym!(b"SoapySDRDevice_setGainMode\0"),
                set_dc_offset_mode: opt!(b"SoapySDRDevice_setDCOffsetMode\0"),
                write_setting: sym!(b"SoapySDRDevice_writeSetting\0"),
                list_antennas: sym!(b"SoapySDRDevice_listAntennas\0"),
                set_antenna: sym!(b"SoapySDRDevice_setAntenna\0"),
                get_antenna: sym!(b"SoapySDRDevice_getAntenna\0"),
                setup_stream: sym!(b"SoapySDRDevice_setupStream\0"),
                close_stream: sym!(b"SoapySDRDevice_closeStream\0"),
                activate_stream: sym!(b"SoapySDRDevice_activateStream\0"),
                deactivate_stream: sym!(b"SoapySDRDevice_deactivateStream\0"),
                read_stream: sym!(b"SoapySDRDevice_readStream\0"),
                _lib: lib,
            }
        };
        // (0.7 has another setupStream: the stream comes back through a pointer)
        let abi = unsafe { CStr::from_ptr((api.abi_version)()) }.to_string_lossy().into_owned();
        if !abi.starts_with("0.8") {
            why.push(format!("{name}: SoapySDR ABI {abi}, 0.8 needed"));
            continue;
        }
        return Ok(api);
    }
    Err(format!("libSoapySDR 0.8 not found ({})", why.join("; ")))
}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(load_api).as_ref().map_err(|e| e.clone())
}

fn last_error(api: &Api, what: &str) -> String {
    let p = unsafe { (api.last_error)() };
    let msg = if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().trim().to_string() };
    if msg.is_empty() {
        what.to_string()
    } else {
        format!("{what}: {msg}")
    }
}

/// A string SoapySDR made for us (freed here).
fn take_string(api: &Api, p: *mut c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { (api.free)(p as *mut c_void) };
    s
}

/// A list of strings SoapySDR made for us (freed here).
fn take_strings(api: &Api, p: *mut *mut c_char, n: usize) -> Vec<String> {
    if p.is_null() {
        return Vec::new();
    }
    let list = (0..n)
        .map(|i| unsafe { *p.add(i) })
        .filter(|s| !s.is_null())
        .map(|s| unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned())
        .collect();
    let mut p = p;
    unsafe { (api.strings_clear)(&mut p, n) };
    list
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// One driver call at a time that may open a receiver: the search (some
/// drivers open every receiver to list it) and the opening and closing of
/// the receiver in use.
static DRIVER: Mutex<()> = Mutex::new(());

fn driver_lock() -> std::sync::MutexGuard<'static, ()> {
    DRIVER.lock().unwrap_or_else(|e| e.into_inner())
}

/// The last search for receivers, and whether one runs.
struct Search {
    at: Option<std::time::Instant>,
    list: Vec<(String, String)>,
    running: bool,
}

static SEARCH: Mutex<Search> = Mutex::new(Search { at: None, list: Vec::new(), running: false });
/// Searches that found another list than the one before.
static SEARCH_CHANGES: AtomicU64 = AtomicU64::new(0);

/// The receivers SoapySDR finds: (arguments that open one, its name), as the
/// last search found them. A search takes seconds on some computers (2.2 s
/// on one with an Airspy and the sound cards of an audio module), and it ran
/// where the audio is made: listeners heard a gap whenever an admin opened
/// the page. So it runs in a thread of its own, at most every half minute;
/// `list_changes` says when it found something else (the settings are sent
/// again).
pub fn list_devices() -> Vec<(String, String)> {
    let mut s = SEARCH.lock().unwrap_or_else(|e| e.into_inner());
    if !s.running && s.at.is_none_or(|t| t.elapsed().as_secs() >= 30) {
        s.running = true;
        let started = std::thread::Builder::new().name("soapy-search".into()).spawn(|| {
            let list = {
                let _one = driver_lock();
                enumerate()
            };
            let mut s = SEARCH.lock().unwrap_or_else(|e| e.into_inner());
            if s.list != list {
                SEARCH_CHANGES.fetch_add(1, Ordering::Relaxed);
            }
            s.list = list;
            s.at = Some(std::time::Instant::now());
            s.running = false;
        });
        if started.is_err() {
            s.running = false;
        }
    }
    s.list.clone()
}

/// How many searches found another list of receivers than the one before.
pub fn list_changes() -> u64 {
    SEARCH_CHANGES.load(Ordering::Relaxed)
}

/// A SoapySDR driver is native code: one that crashes takes the whole
/// program with it (reported: SDRplay on Windows without its API service
/// running). With the receiver in the settings it would fall again at every
/// start, until settings.json was edited by hand. So a file in the data
/// folder marks the search, the opening and the closing; found at the next
/// start (the program fell meanwhile), SoapySDR is held: neither searched
/// nor opened until the admin tries again (`release`).
pub mod guard {
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock};

    static FILE: OnceLock<PathBuf> = OnceLock::new();
    /// What the program was doing with SoapySDR when it fell.
    static HELD: Mutex<Option<String>> = Mutex::new(None);
    const PREFIX: &str = "held: ";

    /// At the start of the program: held since a start before, or now.
    pub fn init(data_dir: &Path) -> Option<String> {
        let file = FILE.get_or_init(|| data_dir.join("soapysdr-guard")).clone();
        let what = std::fs::read_to_string(&file).ok()?.trim().to_string();
        let what = what.strip_prefix(PREFIX).unwrap_or(&what).to_string();
        let what = if what.is_empty() { "using SoapySDR".to_string() } else { what };
        log::error!(
            "SoapySDR: MagicDAB ended while {what} (the SoapySDR driver crashed?): no SoapySDR receiver until it is tried again (Settings > Receiver)"
        );
        let _ = std::fs::write(&file, format!("{PREFIX}{what}"));
        *HELD.lock().unwrap() = Some(what.clone());
        Some(what)
    }

    /// What the program was doing when it fell, while SoapySDR is held.
    pub fn held() -> Option<String> {
        HELD.lock().unwrap().clone()
    }

    /// The admin tries again.
    pub fn release() {
        if HELD.lock().unwrap().take().is_some() {
            log::info!("SoapySDR: tried again");
            if let Some(f) = FILE.get() {
                let _ = std::fs::remove_file(f);
            }
        }
    }

    pub(super) fn mark(what: &str) {
        if let Some(f) = FILE.get() {
            let _ = std::fs::write(f, what);
        }
    }

    pub(super) fn unmark() {
        if HELD.lock().unwrap().is_none() {
            if let Some(f) = FILE.get() {
                let _ = std::fs::remove_file(f);
            }
        }
    }

    /// The error of a receiver not opened while held (with the state of the
    /// SDRplay API service where it is known to be down: outgoing.rs tells it
    /// the interface).
    pub fn error(what: &str) -> String {
        let service = if what.to_ascii_lowercase().contains("sdrplay") { super::sdrplay_service().note() } else { None };
        match service {
            Some(n) => format!("SoapySDR held: MagicDAB ended while {what}, the driver crashed? ({n})"),
            None => {
                format!("SoapySDR held: MagicDAB ended while {what}, the driver crashed? (SDRplay: is the SDRplay API service running?)")
            }
        }
    }
}

/// The SDRplay API service of Windows, which the SDRplay driver talks to. When it
/// stops, the receiver sends nothing, and closing it took MagicDAB down (a
/// user's service had been set to Disabled by some other program).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdrplayService {
    Running,
    Stopped,
    Disabled,
    /// Not Windows, no such service, or not to be asked.
    Unknown,
}

impl SdrplayService {
    /// What an error says of a service that is down (outgoing.rs: the kind of problem).
    pub fn note(self) -> Option<&'static str> {
        match self {
            SdrplayService::Stopped => Some("SDRplay API service stopped"),
            SdrplayService::Disabled => Some("SDRplay API service disabled"),
            _ => None,
        }
    }
}

pub fn sdrplay_service() -> SdrplayService {
    #[cfg(windows)]
    {
        win_service::state()
    }
    #[cfg(not(windows))]
    {
        SdrplayService::Unknown
    }
}

#[cfg(windows)]
mod win_service {
    use super::SdrplayService;
    use std::ffi::c_void;

    /// SERVICE_STATUS
    #[repr(C)]
    #[derive(Default)]
    struct ServiceStatus {
        service_type: u32,
        current_state: u32,
        controls_accepted: u32,
        win32_exit_code: u32,
        service_specific_exit_code: u32,
        check_point: u32,
        wait_hint: u32,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenSCManagerW(machine: *const u16, database: *const u16, access: u32) -> *mut c_void;
        fn OpenServiceW(manager: *mut c_void, name: *const u16, access: u32) -> *mut c_void;
        fn GetServiceKeyNameW(manager: *mut c_void, display_name: *const u16, key: *mut u16, len: *mut u32) -> i32;
        fn QueryServiceStatus(service: *mut c_void, status: *mut ServiceStatus) -> i32;
        fn QueryServiceConfigW(service: *mut c_void, config: *mut c_void, size: u32, needed: *mut u32) -> i32;
        fn CloseServiceHandle(handle: *mut c_void) -> i32;
    }

    const SC_MANAGER_CONNECT: u32 = 0x0001;
    const SERVICE_QUERY_CONFIG: u32 = 0x0001;
    const SERVICE_QUERY_STATUS: u32 = 0x0004;
    const SERVICE_RUNNING: u32 = 4;
    const SERVICE_DISABLED: u32 = 4;

    pub fn state() -> SdrplayService {
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let access = SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG;
        unsafe {
            let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if manager.is_null() {
                return SdrplayService::Unknown;
            }
            let mut service = OpenServiceW(manager, wide("SDRplayAPIService").as_ptr(), access);
            if service.is_null() {
                // (its key name from the name the Services window shows)
                let mut key = [0u16; 257];
                let mut len = 256u32;
                if GetServiceKeyNameW(manager, wide("SDRplay API Service").as_ptr(), key.as_mut_ptr(), &mut len) != 0 {
                    service = OpenServiceW(manager, key.as_ptr(), access);
                }
            }
            if service.is_null() {
                CloseServiceHandle(manager);
                return SdrplayService::Unknown;
            }
            let mut status = ServiceStatus::default();
            let running = QueryServiceStatus(service, &mut status) != 0 && status.current_state == SERVICE_RUNNING;
            // QUERY_SERVICE_CONFIGW (8 KB at most): its start type is the second u32
            let mut config = vec![0u64; 1024];
            let mut needed = 0u32;
            let disabled = QueryServiceConfigW(service, config.as_mut_ptr() as *mut c_void, (config.len() * 8) as u32, &mut needed) != 0
                && *(config.as_ptr() as *const u32).add(1) == SERVICE_DISABLED;
            CloseServiceHandle(service);
            CloseServiceHandle(manager);
            if running {
                SdrplayService::Running
            } else if disabled {
                SdrplayService::Disabled
            } else {
                SdrplayService::Stopped
            }
        }
    }
}

fn enumerate() -> Vec<(String, String)> {
    let Ok(api) = api() else { return Vec::new() };
    if guard::held().is_some() {
        return Vec::new();
    }
    guard::mark("searching for receivers");
    let out = enumerate_with(api);
    guard::unmark();
    out
}

fn enumerate_with(api: &Api) -> Vec<(String, String)> {
    let mut n = 0usize;
    let list = unsafe { (api.enumerate)(c"".as_ptr(), &mut n) };
    if list.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for k in unsafe { std::slice::from_raw_parts(list, n) } {
        let mut pairs = Vec::new();
        for j in 0..k.size {
            let (key, val) = unsafe { (*k.keys.add(j), *k.vals.add(j)) };
            if key.is_null() || val.is_null() {
                continue;
            }
            let key = unsafe { CStr::from_ptr(key) }.to_string_lossy().into_owned();
            let val = unsafe { CStr::from_ptr(val) }.to_string_lossy().into_owned();
            pairs.push((key, val));
        }
        let get = |k: &str| pairs.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        // (sound cards, through the audio module some SoapySDR packages
        // bring: 192 kS/s at most, nothing to receive DAB with)
        if get("driver").as_deref() == Some("audio") {
            continue;
        }
        // driver and serial open this one again (labels may have spaces and commas)
        let mut args = get("driver").map(|d| format!("driver={d}")).unwrap_or_default();
        if let Some(s) = get("serial") {
            args += &format!("{}serial={s}", if args.is_empty() { "" } else { "," });
        }
        let label = get("label").unwrap_or_else(|| args.clone());
        out.push((args, label));
    }
    unsafe { (api.kwargs_list_clear)(list, n) };
    out
}

/// One gain of the table: what to set and how many dB it is (roughly, for
/// SDRplay: 98 dB less the reductions, the LNA state counted as 6 dB).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Gain {
    Overall(f64),
    Reduction {
        rfgr: u32,
        ifgr: u32,
    },
    /// LNA, mixer and VGA indices (Airspy).
    Stages([u8; 3]),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Step {
    gain: Gain,
    db: f32,
}

/// SDRplay: from the lowest gain to the highest, 2 dB at a time. The IF
/// reduction stays in a band that moves down with the LNA state, so the LNA
/// gives its gain first and the IF stage is not driven hard (for an RSP1A in
/// Band III: RFGR 7 / IFGR 56 up to RFGR 0 / IFGR 20).
fn reduction_table(rf: Range, ifr: Range) -> Vec<Step> {
    let rf_top = (rf.maximum.max(0.0) as u32).min(7);
    let rf_low = rf.minimum.max(0.0) as u32;
    let (if_min, if_max) = (ifr.minimum.max(0.0) as u32, ifr.maximum.max(0.0) as u32);
    let mut out = Vec::new();
    for rfgr in (rf_low..=rf_top).rev() {
        let hi = if rfgr == rf_top { if_max.min(56) } else { 30 + 2 * rfgr };
        let lo = if rfgr == rf_low { if_min } else { 24 + 2 * rfgr };
        let (lo, hi) = (lo.clamp(if_min, if_max), hi.clamp(if_min, if_max));
        let mut ifgr = hi;
        while ifgr >= lo {
            let db = 98.0 - (6 * rfgr + ifgr) as f32;
            if out.last().is_none_or(|s: &Step| db > s.db) {
                out.push(Step { gain: Gain::Reduction { rfgr, ifgr }, db });
            }
            if ifgr < lo + 2 {
                break;
            }
            ifgr -= 2;
        }
    }
    out
}

/// Other drivers: their overall gain range, 2 dB at a time (or their step).
fn overall_table(r: Range) -> Vec<Step> {
    if r.maximum.is_nan() || r.maximum <= r.minimum {
        return vec![Step { gain: Gain::Overall(r.minimum), db: r.minimum as f32 }];
    }
    let step = r.step.max(2.0);
    let mut out = Vec::new();
    let mut g = r.minimum;
    while g < r.maximum - 0.01 {
        out.push(Step { gain: Gain::Overall(g), db: g as f32 });
        g += step;
    }
    out.push(Step { gain: Gain::Overall(r.maximum), db: r.maximum as f32 });
    out
}

/// Airspy's linearity presets, highest gain first as the vendor lists them
/// (LNA, mixer and VGA indices, 0-15 each).
const AIRSPY_LNA: [u8; 22] = [14, 14, 14, 13, 12, 10, 9, 9, 8, 9, 8, 6, 5, 3, 1, 0, 0, 0, 0, 0, 0, 0];
const AIRSPY_MIXER: [u8; 22] = [12, 12, 11, 9, 8, 7, 6, 6, 5, 0, 0, 1, 0, 0, 2, 2, 1, 1, 1, 1, 0, 0];
const AIRSPY_VGA: [u8; 22] = [13, 12, 11, 11, 11, 11, 11, 10, 10, 10, 10, 10, 10, 10, 10, 10, 9, 8, 7, 6, 5, 4];

/// Airspy: its linearity presets from the lowest gain to the highest. They
/// keep the LNA low as long as the VGA can give the gain, which is what DAB
/// next to strong multiplexes needs (the driver's overall gain fills the LNA
/// first). Its tuner is the R820T of many RTL-SDRs: the gains are given as
/// they would be there, so the same signal shows about the same gain and RF
/// level on both.
fn airspy_table() -> Vec<Step> {
    (0..AIRSPY_LNA.len())
        .rev()
        .map(|k| {
            let (lna, mix, vga) = (AIRSPY_LNA[k], AIRSPY_MIXER[k], AIRSPY_VGA[k]);
            let tenths = crate::r82xx::stages_gain(lna as usize, mix as usize, vga as usize);
            Step { gain: Gain::Stages([lna, mix, vga]), db: tenths as f32 / 10.0 }
        })
        .collect()
}

/// How the receiver gives DAB its 2.048 MS/s.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Rate {
    /// It runs at 2.048 MS/s.
    Native,
    /// It runs at this rate, converted here.
    Converted(u32),
}

fn in_range(r: &Range, x: f64) -> bool {
    if x < r.minimum - 1.0 || x > r.maximum + 1.0 {
        return false;
    }
    if r.step <= 0.0 || r.maximum - r.minimum < 1.0 {
        return true;
    }
    let k = ((x - r.minimum) / r.step).round();
    (r.minimum + k * r.step - x).abs() <= 1.0
}

/// The rate to run at, of the rates the driver lists (ranges; a single rate
/// is a range of one). A driver that lists none is asked for 2.048 MS/s.
fn choose_rate(name: &str, rates: &[Range]) -> Result<Rate, String> {
    let want = SAMPLE_RATE as f64;
    if rates.is_empty() || rates.iter().any(|r| in_range(r, want)) {
        return Ok(Rate::Native);
    }
    // the lowest rate of each range above 2.048 MS/s
    let mut above: Vec<u32> = rates
        .iter()
        .filter(|r| r.maximum >= want)
        .map(|r| {
            if r.minimum >= want {
                r.minimum
            } else if r.step > 0.0 {
                r.minimum + ((want - r.minimum) / r.step).ceil() * r.step
            } else {
                want
            }
        })
        .map(|x| x.round() as u32)
        .collect();
    above.sort_unstable();
    if let Some(&rate) = above.iter().find(|&&r| resample::can_convert(r, SAMPLE_RATE)) {
        return Ok(Rate::Converted(rate));
    }
    let top = rates.iter().map(|r| r.maximum).fold(0.0, f64::max);
    if top < want {
        Err(format!("{name}: at most {:.3} MS/s, too narrow for DAB (2.048 MS/s)", top / 1e6))
    } else {
        let list: Vec<String> = above.iter().map(|r| format!("{:.3}", *r as f64 / 1e6)).collect();
        Err(format!("{name}: no 2.048 MS/s, and its rates ({} MS/s) do not convert to it", list.join(", ")))
    }
}

/// The rates the receiver lists (empty: none listed).
fn sample_rates(api: &Api, dev: Dev) -> Vec<Range> {
    if let Some(f) = api.get_sample_rate_range {
        let mut n = 0usize;
        let p = unsafe { f(dev, SOAPY_SDR_RX, 0, &mut n) };
        if !p.is_null() {
            let list = unsafe { std::slice::from_raw_parts(p, n) }.to_vec();
            unsafe { (api.free)(p as *mut c_void) };
            if !list.is_empty() {
                return list;
            }
        }
    }
    if let Some(f) = api.list_sample_rates {
        let mut n = 0usize;
        let p = unsafe { f(dev, SOAPY_SDR_RX, 0, &mut n) };
        if !p.is_null() {
            let list = unsafe { std::slice::from_raw_parts(p, n) }.iter().map(|&r| Range { minimum: r, maximum: r, step: 0.0 }).collect();
            unsafe { (api.free)(p as *mut c_void) };
            return list;
        }
    }
    Vec::new()
}

struct DevPtr(Dev);
unsafe impl Send for DevPtr {}
unsafe impl Sync for DevPtr {}

struct StreamPtr(Stream);
unsafe impl Send for StreamPtr {}
unsafe impl Sync for StreamPtr {}

struct Shared {
    dev: DevPtr,
    stream: StreamPtr,
    /// Control calls one at a time (the read thread runs beside them).
    ctrl: Mutex<()>,
    callback: SampleCallback,
    agc: Mutex<SoftAgc>,
    table: Vec<Step>,
    gain_index: AtomicUsize,
    gain_ceiling: AtomicUsize,
    /// Asked for by the AGC in the read thread, set by the gain thread.
    gain_request: AtomicUsize,
    software_agc: AtomicBool,
    stop: AtomicBool,
    running: AtomicBool,
    level: Level,
    /// The RFGR set now (SDRplay: only set when it changes, it is slow).
    rfgr: Mutex<Option<u32>>,
    /// The stages set now (Airspy: only those that change, each one is a USB request).
    stages: Mutex<Option<[u8; 3]>>,
    /// The rate the receiver really gave over the last seconds (S/s, 0: not measured yet).
    measured_rate: AtomicU32,
}

impl Shared {
    fn set_gain_index(&self, api: &Api, i: usize) {
        let Some(step) = self.table.get(i) else { return };
        let _g = self.ctrl.lock().unwrap();
        let dev = self.dev.0;
        let ok = unsafe {
            match step.gain {
                Gain::Overall(db) => (api.set_gain)(dev, SOAPY_SDR_RX, 0, db) == 0,
                Gain::Reduction { rfgr, ifgr } => {
                    let mut current = self.rfgr.lock().unwrap();
                    let rf_ok = *current == Some(rfgr) || (api.set_gain_element)(dev, SOAPY_SDR_RX, 0, c"RFGR".as_ptr(), rfgr as f64) == 0;
                    if rf_ok {
                        *current = Some(rfgr);
                    }
                    rf_ok && (api.set_gain_element)(dev, SOAPY_SDR_RX, 0, c"IFGR".as_ptr(), ifgr as f64) == 0
                }
                Gain::Stages(want) => {
                    let mut current = self.stages.lock().unwrap();
                    let names = [c"LNA", c"MIX", c"VGA"];
                    // (in the vendor's order: the VGA first, the LNA last)
                    let ok = [2, 1, 0].into_iter().all(|k| {
                        current.is_some_and(|c| c[k] == want[k])
                            || (api.set_gain_element)(dev, SOAPY_SDR_RX, 0, names[k].as_ptr(), want[k] as f64) == 0
                    });
                    *current = ok.then_some(want);
                    ok
                }
            }
        };
        if ok {
            self.gain_index.store(i, Ordering::Relaxed);
        } else {
            log::warn!("{}", last_error(api, &format!("SoapySDR: cannot set the gain {:?}", step.gain)));
        }
    }
}

/// Reads of no samples in a row before the stream is started again, and
/// restarts in a row (no samples between them) before the receiver is given up.
const QUIET_READS: u32 = 10;
const MAX_RESTARTS: u32 = 3;
/// The samples are counted this long against the receiver's rate: what is
/// lost on the way (the driver's buffer overflowing, USB) comes into the log.
const COUNT_SECS: f64 = 10.0;

/// Samples from the receiver (at `rate`) to the callback (`resampler`: a
/// receiver at another rate than 2.048 MS/s; the AGC sees what it gives).
fn read_thread(sh: Arc<Shared>, rate: u32, mut resampler: Option<Resampler>) {
    let Ok(api) = api() else { return };
    let mut buf = vec![Complex32::new(0.0, 0.0); 32768];
    let mut failures = 0u32;
    let mut overflows = 0u64;
    let (mut quiet, mut restarts, mut restarted) = (0u32, 0u32, 0u64);
    // (the receiver streams for a while: its driver survived the opening)
    let mut opening = Some(std::time::Instant::now());
    // samples and overflows counted since `window` (the first one, of the
    // start, only measures)
    let (mut window, mut got, mut overflowed, mut counted) = (std::time::Instant::now(), 0u64, 0u64, false);
    while !sh.stop.load(Ordering::Relaxed) {
        if opening.is_some_and(|t| t.elapsed().as_secs() >= 5) {
            opening = None;
            guard::unmark();
        }
        let secs = window.elapsed().as_secs_f64();
        if secs >= COUNT_SECS {
            let missing = 100.0 * (1.0 - got as f64 / (rate as f64 * secs));
            if counted && (overflowed > 0 || missing > 0.5) {
                log::info!(
                    "SoapySDR: {:.1} % of the samples missing in the last {secs:.0} s ({overflowed} overflows of the driver's buffer)",
                    missing.max(0.0)
                );
            }
            sh.measured_rate.store((got as f64 / secs) as u32, Ordering::Relaxed);
            (window, got, overflowed, counted) = (std::time::Instant::now(), 0, 0, true);
        }
        let mut flags: c_int = 0;
        let mut time: c_longlong = 0;
        let ptrs = [buf.as_mut_ptr() as *mut c_void];
        let n = unsafe { (api.read_stream)(sh.dev.0, sh.stream.0, ptrs.as_ptr(), buf.len(), &mut flags, &mut time, 200_000) };
        if n > 0 {
            (failures, quiet, restarts) = (0, 0, 0);
            got += n as u64;
            let samples = &buf[..n as usize];
            match resampler.as_mut() {
                Some(r) => {
                    let out = r.process(samples);
                    if !out.is_empty() {
                        (sh.callback)(out);
                    }
                }
                None => (sh.callback)(samples),
            }
            agc_step(&sh, samples);
            continue;
        }
        match n {
            SOAPY_SDR_TIMEOUT => continue,
            SOAPY_SDR_OVERFLOW => {
                overflows += 1;
                overflowed += 1;
                if overflows.is_power_of_two() {
                    log::debug!("SoapySDR: {overflows} overflows (samples lost)");
                }
            }
            // no samples and no error: a receiver that stopped streaming
            0 => {
                quiet += 1;
                if quiet >= QUIET_READS {
                    quiet = 0;
                    if restarts >= MAX_RESTARTS {
                        log::warn!("SoapySDR: no samples after {restarts} restarts of the stream, receiver unplugged?");
                        break;
                    }
                    restarts += 1;
                    restarted += 1;
                    log::info!("SoapySDR: the receiver stopped streaming, stream started again ({restarted} since opening)");
                    let started = {
                        let _g = sh.ctrl.lock().unwrap();
                        unsafe {
                            (api.deactivate_stream)(sh.dev.0, sh.stream.0, 0, 0);
                            (api.activate_stream)(sh.dev.0, sh.stream.0, 0, 0, 0) == 0
                        }
                    };
                    if !started {
                        log::warn!("{}", last_error(api, "SoapySDR: cannot start the stream again"));
                        break;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                failures += 1;
                if failures >= 20 {
                    log::warn!("SoapySDR: the stream ended (readStream {n}), receiver unplugged?");
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
    sh.running.store(false, Ordering::Relaxed);
}

fn agc_step(sh: &Shared, samples: &[Complex32]) {
    let i = sh.gain_index.load(Ordering::Relaxed);
    let up_ratio = match (sh.table.get(i), sh.table.get(i + 1)) {
        (Some(a), Some(b)) => 10f32.powf((b.db - a.db) / 10.0),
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

pub struct SoapySdr {
    args: String,
    bias_tee: bool,
    ppm: i32,
    shared: Option<Arc<Shared>>,
    thread: Option<JoinHandle<()>>,
    gain_thread: Option<JoinHandle<()>>,
    ceiling: Option<usize>,
    frequency: u32,
    mode: GainMode,
    error: Option<String>,
    name: String,
    /// SDRplay: gain reductions and settings of its own.
    sdrplay: bool,
    /// Airspy: its own gain presets.
    airspy: bool,
    /// Its own sample rate, converted to 2.048 MS/s here (None: it runs at that).
    device_rate: Option<u32>,
    /// The antenna input asked for (empty: the driver's choice), the ones
    /// the open receiver has and the one it uses.
    antenna: String,
    antennas: Vec<String>,
    antenna_now: Option<String>,
}

unsafe impl Send for SoapySdr {}

impl SoapySdr {
    /// An SDRplay: known from its gains once open, from the arguments before.
    fn is_sdrplay(&self) -> bool {
        self.sdrplay || self.args.to_ascii_lowercase().contains("sdrplay")
    }

    /// `args`: SoapySDR device arguments ("driver=sdrplay", "driver=airspy,serial=…"), empty for the first receiver found.
    pub fn new(args: String, bias_tee: bool, antenna: String) -> Self {
        SoapySdr {
            args,
            bias_tee,
            ppm: 0,
            shared: None,
            thread: None,
            gain_thread: None,
            ceiling: None,
            frequency: 0,
            mode: GainMode::Software,
            error: None,
            name: String::new(),
            sdrplay: false,
            airspy: false,
            device_rate: None,
            antenna: antenna.trim().to_string(),
            antennas: Vec::new(),
            antenna_now: None,
        }
    }

    fn write(api: &Api, dev: Dev, key: &str, value: &str) {
        let (k, v) = (cstr(key), cstr(value));
        if unsafe { (api.write_setting)(dev, k.as_ptr(), v.as_ptr()) } != 0 {
            log::debug!("{}", last_error(api, &format!("SoapySDR: setting {key}={value}")));
        }
    }

    fn antenna_in_use(api: &Api, dev: Dev) -> Option<String> {
        Some(take_string(api, unsafe { (api.get_antenna)(dev, SOAPY_SDR_RX, 0) })).filter(|a| !a.is_empty())
    }

    /// The antenna input asked for, if the receiver has one by that name.
    fn select_antenna(&self, api: &Api, dev: Dev) {
        if self.antenna.is_empty() {
            return;
        }
        if !self.antennas.contains(&self.antenna) {
            log::warn!("SoapySDR: {} has no antenna \"{}\" (it has: {})", self.name, self.antenna, self.antennas.join(", "));
            return;
        }
        let name = cstr(&self.antenna);
        if unsafe { (api.set_antenna)(dev, SOAPY_SDR_RX, 0, name.as_ptr()) } != 0 {
            log::warn!("{}", last_error(api, &format!("SoapySDR: cannot choose the antenna {}", self.antenna)));
        }
    }

    /// SDRplay's settings: the DAB notch off, the FM notch on, bias-T as set.
    fn sdrplay_settings(&self, api: &Api, dev: Dev) {
        Self::write(api, dev, "dabnotch_ctrl", "false");
        Self::write(api, dev, "rfnotch_ctrl", "true");
        Self::write(api, dev, "biasT_ctrl", if self.bias_tee { "true" } else { "false" });
    }

    fn gain_table(&mut self, api: &Api, dev: Dev, driver: &str) -> Vec<Step> {
        let mut n = 0usize;
        let gains = take_strings(api, unsafe { (api.list_gains)(dev, SOAPY_SDR_RX, 0, &mut n) }, n);
        let has = |name: &str| gains.iter().any(|g| g == name);
        self.sdrplay = has("RFGR") && has("IFGR");
        self.airspy = !self.sdrplay && driver.eq_ignore_ascii_case("airspy") && has("LNA") && has("MIX") && has("VGA");
        let table = if self.sdrplay {
            let rf = unsafe { (api.get_gain_element_range)(dev, SOAPY_SDR_RX, 0, c"RFGR".as_ptr()) };
            let ifr = unsafe { (api.get_gain_element_range)(dev, SOAPY_SDR_RX, 0, c"IFGR".as_ptr()) };
            reduction_table(rf, ifr)
        } else if self.airspy {
            airspy_table()
        } else {
            overall_table(unsafe { (api.get_gain_range)(dev, SOAPY_SDR_RX, 0) })
        };
        log::info!(
            "SoapySDR: gains {} ({} steps, {:.0} to {:.0} dB)",
            gains.join(", "),
            table.len(),
            table.first().map_or(0.0, |s| s.db),
            table.last().map_or(0.0, |s| s.db)
        );
        table
    }

    fn open(&mut self, frequency: u32, callback: SampleCallback) -> Result<(), String> {
        let api = api()?;
        if let Some(what) = guard::held() {
            return Err(guard::error(&what));
        }
        // (the SDRplay API service down: the receiver would send nothing, and
        // closing it again could crash; MagicDAB tries again by itself)
        if self.is_sdrplay() {
            if let Some(n) = sdrplay_service().note() {
                return Err(format!("{n}: start it (Windows Services, SDRplay API Service, startup type Automatic)"));
            }
        }
        // (not while a search runs: some drivers open every receiver to list it)
        let _one = driver_lock();
        // (until it streamed for a while, read_thread; an error: start())
        guard::mark(&format!("opening \"{}\"", self.args.trim()));
        let args = cstr(self.args.trim());
        let dev = unsafe { (api.make)(args.as_ptr()) };
        if dev.is_null() {
            return Err(last_error(api, &format!("no SoapySDR receiver for \"{}\"", self.args.trim())));
        }
        // (closed by stop() from here on, also when something below fails)
        let driver = take_string(api, unsafe { (api.driver_key)(dev) });
        let hardware = take_string(api, unsafe { (api.hardware_key)(dev) });
        // ("Airspy Airspy": the name once)
        self.name = if hardware.eq_ignore_ascii_case(&driver) { driver.clone() } else { format!("{driver} {hardware}") }.trim().to_string();
        // (first: an RSPduo opens its other tuner for "Tuner 2")
        let mut n = 0usize;
        self.antennas = take_strings(api, unsafe { (api.list_antennas)(dev, SOAPY_SDR_RX, 0, &mut n) }, n);
        self.select_antenna(api, dev);
        let table = self.gain_table(api, dev, &driver);
        let fail = |what: &str| {
            let e = last_error(api, what);
            unsafe { (api.unmake)(dev) };
            Err(e)
        };
        let rate = match choose_rate(&self.name, &sample_rates(api, dev)) {
            Ok(r) => r,
            Err(e) => {
                unsafe { (api.unmake)(dev) };
                return Err(e);
            }
        };
        let hz = match rate {
            Rate::Native => SAMPLE_RATE,
            Rate::Converted(r) => r,
        };
        self.device_rate = (hz != SAMPLE_RATE).then_some(hz);
        unsafe {
            if (api.set_sample_rate)(dev, SOAPY_SDR_RX, 0, hz as f64) != 0 {
                return fail(&format!("SoapySDR: cannot set {:.3} MS/s", hz as f64 / 1e6));
            }
            let got = (api.get_sample_rate)(dev, SOAPY_SDR_RX, 0);
            if (got - hz as f64).abs() > 100.0 {
                let e = format!("{}: asked for {:.3} MS/s, it gives {:.3} MS/s", self.name, hz as f64 / 1e6, got / 1e6);
                (api.unmake)(dev);
                return Err(e);
            }
            // (the width of a DAB block; a driver without it takes the nearest)
            (api.set_bandwidth)(dev, SOAPY_SDR_RX, 0, 1_536_000.0);
            if let Some(dc) = api.set_dc_offset_mode {
                dc(dev, SOAPY_SDR_RX, 0, true);
            }
            if self.ppm != 0 {
                if let Some(f) = api.set_frequency_correction {
                    f(dev, SOAPY_SDR_RX, 0, self.ppm as f64);
                }
            }
            if self.sdrplay {
                self.sdrplay_settings(api, dev);
            } else if self.bias_tee {
                // (the key of the Airspy and RTL-SDR drivers; off is left to
                // the driver, or to "biastee=true" in the receiver's arguments)
                Self::write(api, dev, "biastee", "true");
            }
            if (api.set_frequency)(dev, SOAPY_SDR_RX, 0, frequency as f64, std::ptr::null()) != 0 {
                return fail("SoapySDR: cannot tune");
            }
        }
        let channels = [0usize];
        let stream = unsafe { (api.setup_stream)(dev, SOAPY_SDR_RX, c"CF32".as_ptr(), channels.as_ptr(), 1, std::ptr::null()) };
        if stream.is_null() {
            return fail("SoapySDR: cannot set up the stream");
        }
        if unsafe { (api.activate_stream)(dev, stream, 0, 0, 0) } != 0 {
            unsafe { (api.close_stream)(dev, stream) };
            return fail("SoapySDR: cannot start the stream");
        }
        // (some SoapySDRPlay3 versions apply these only once streaming)
        if self.sdrplay {
            self.sdrplay_settings(api, dev);
        }
        self.antenna_now = Self::antenna_in_use(api, dev);
        if self.antennas.contains(&self.antenna) && self.antenna_now.as_ref() != Some(&self.antenna) {
            self.select_antenna(api, dev);
            self.antenna_now = Self::antenna_in_use(api, dev);
        }
        if self.antennas.len() > 1 {
            log::info!("SoapySDR: antenna {} (of {})", self.antenna_now.as_deref().unwrap_or("?"), self.antennas.join(", "));
        }
        let tenths: Vec<i32> = table.iter().map(|s| (s.db * 10.0).round() as i32).collect();
        let start = default_gain_index(&tenths);
        let ceiling = self.ceiling.unwrap_or(start).min(table.len().saturating_sub(1));
        let shared = Arc::new(Shared {
            dev: DevPtr(dev),
            stream: StreamPtr(stream),
            ctrl: Mutex::new(()),
            callback,
            agc: Mutex::new(SoftAgc::new()),
            table,
            gain_index: AtomicUsize::new(start.min(ceiling)),
            gain_ceiling: AtomicUsize::new(ceiling),
            gain_request: AtomicUsize::new(usize::MAX),
            software_agc: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            running: AtomicBool::new(true),
            level: Level::default(),
            rfgr: Mutex::new(None),
            stages: Mutex::new(None),
            measured_rate: AtomicU32::new(0),
        });
        self.shared = Some(shared.clone());
        self.frequency = frequency;
        self.apply_gain();
        let resampler = match rate {
            Rate::Native => None,
            Rate::Converted(r) => {
                let rs =
                    Resampler::new(r, SAMPLE_RATE).ok_or_else(|| format!("{}: {:.3} MS/s does not convert", self.name, r as f64 / 1e6))?;
                let (up, down) = rs.ratio();
                log::info!(
                    "SoapySDR: {} has no 2.048 MS/s, it runs at {:.3} MS/s, converted here ({up}/{down}, {} taps)",
                    self.name,
                    r as f64 / 1e6,
                    rs.taps()
                );
                Some(rs)
            }
        };
        let sh = shared.clone();
        self.gain_thread = std::thread::Builder::new().name("soapy-gain".into()).spawn(move || gain_thread(sh)).ok();
        self.thread = Some(
            std::thread::Builder::new()
                .name("soapy".into())
                .spawn(move || read_thread(shared, hz, resampler))
                .map_err(|e| e.to_string())?,
        );
        log::info!("SoapySDR: {} receiving at {} kHz", self.name, frequency / 1000);
        Ok(())
    }

    fn apply_gain(&self) {
        let (Some(sh), Ok(api)) = (&self.shared, api()) else { return };
        let dev = sh.dev.0;
        match &self.mode {
            GainMode::Hardware => {
                sh.software_agc.store(false, Ordering::Relaxed);
                let _g = sh.ctrl.lock().unwrap();
                if self.sdrplay {
                    // (its default setpoint pumps on DAB's peaks)
                    Self::write(api, dev, "agc_setpoint", "-34");
                }
                unsafe { (api.set_gain_mode)(dev, SOAPY_SDR_RX, 0, true) };
                // (the receiver moves its stages itself: all set again after)
                *sh.stages.lock().unwrap() = None;
            }
            GainMode::Software => {
                {
                    let _g = sh.ctrl.lock().unwrap();
                    unsafe { (api.set_gain_mode)(dev, SOAPY_SDR_RX, 0, false) };
                }
                sh.software_agc.store(true, Ordering::Relaxed);
                let i = sh.gain_index.load(Ordering::Relaxed).min(sh.gain_ceiling.load(Ordering::Relaxed));
                sh.set_gain_index(api, i.min(sh.table.len().saturating_sub(1)));
            }
            GainMode::Manual { index } => {
                sh.software_agc.store(false, Ordering::Relaxed);
                {
                    let _g = sh.ctrl.lock().unwrap();
                    unsafe { (api.set_gain_mode)(dev, SOAPY_SDR_RX, 0, false) };
                }
                sh.set_gain_index(api, (*index).min(sh.table.len().saturating_sub(1)));
            }
        }
    }
}

impl InputDevice for SoapySdr {
    fn status(&self) -> DeviceStatus {
        let (gains, gi, level) = match &self.shared {
            Some(sh) => (sh.table.iter().map(|s| s.db).collect::<Vec<_>>(), Some(sh.gain_index.load(Ordering::Relaxed)), sh.level.load()),
            None => (Vec::new(), None, None),
        };
        let hardware = matches!(self.mode, GainMode::Hardware);
        let gain_db = gi.and_then(|i| gains.get(i).copied()).filter(|_| !hardware);
        let level = level.filter(|_| !hardware);
        let rf_level = level.and_then(|(i, power)| gains.get(i).map(|&g| crate::estimate_rf_level(g, power)));
        let gain_room = level.filter(|&(i, _)| Some(i) == gi).map(|(_, power)| room_db(power));
        DeviceStatus {
            kind: "soapy".into(),
            name: if self.name.is_empty() { "SoapySDR".into() } else { self.name.clone() },
            connected: self.shared.as_ref().is_some_and(|sh| sh.running.load(Ordering::Relaxed)),
            frequency: self.frequency,
            gain_db,
            gain_index: gi,
            gains,
            rf_level,
            gain_room,
            error: self.error.clone(),
            antennas: if self.shared.is_some() && self.antennas.len() > 1 { self.antennas.clone() } else { Vec::new() },
            antenna: self.antenna_now.clone().filter(|_| self.shared.is_some() && self.antennas.len() > 1),
            device_rate: self.device_rate.filter(|_| self.shared.is_some()),
            stream_rate: self.shared.as_ref().map(|sh| sh.measured_rate.load(Ordering::Relaxed) as f32 / 1000.0).filter(|&r| r > 0.0),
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
                guard::unmark();
                self.error = Some(e.clone());
                Err(e)
            }
        }
    }

    fn tune(&mut self, frequency: u32) -> Result<(), String> {
        let (Some(sh), Ok(api)) = (&self.shared, api()) else { return Err("device not open".into()) };
        let r = {
            let _g = sh.ctrl.lock().unwrap();
            unsafe { (api.set_frequency)(sh.dev.0, SOAPY_SDR_RX, 0, frequency as f64, std::ptr::null()) }
        };
        if r != 0 {
            return Err(last_error(api, "SoapySDR: cannot tune"));
        }
        sh.level.restart();
        self.frequency = frequency;
        Ok(())
    }

    fn stop(&mut self) {
        let Some(sh) = self.shared.take() else { return };
        sh.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.gain_thread.take() {
            let _ = t.join();
        }
        // (the read thread returns within its timeout)
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // Closing the receiver of a stopped SDRplay API service took MagicDAB
        // down: it is left as it is, never used again (opened anew once the
        // service runs).
        if self.is_sdrplay() {
            if let Some(n) = sdrplay_service().note() {
                log::warn!("SoapySDR: {n}, the receiver is not closed (closing it crashed the driver)");
                return;
            }
        }
        if let Ok(api) = api() {
            let _one = driver_lock();
            guard::mark(&format!("closing \"{}\"", self.args.trim()));
            unsafe {
                (api.deactivate_stream)(sh.dev.0, sh.stream.0, 0, 0);
                (api.close_stream)(sh.dev.0, sh.stream.0);
                (api.unmake)(sh.dev.0);
            }
            guard::unmark();
        }
    }

    fn set_gain_mode(&mut self, mode: GainMode) {
        self.mode = mode;
        self.apply_gain();
    }

    fn set_gain_ceiling(&mut self, index: Option<usize>, jump: bool) {
        self.ceiling = index;
        let (Some(sh), Ok(api)) = (&self.shared, api()) else { return };
        let tenths: Vec<i32> = sh.table.iter().map(|s| (s.db * 10.0).round() as i32).collect();
        let c = index.unwrap_or_else(|| default_gain_index(&tenths)).min(sh.table.len().saturating_sub(1));
        sh.gain_ceiling.store(c, Ordering::Relaxed);
        let i = sh.gain_index.load(Ordering::Relaxed);
        if sh.software_agc.load(Ordering::Relaxed) && (i > c || (jump && i != c)) {
            sh.gain_request.store(usize::MAX, Ordering::Relaxed);
            sh.set_gain_index(api, c);
        }
    }

    fn set_ppm(&mut self, ppm: i32) {
        self.ppm = ppm;
        if let (Some(sh), Ok(api)) = (&self.shared, api()) {
            if let Some(f) = api.set_frequency_correction {
                let _g = sh.ctrl.lock().unwrap();
                unsafe { f(sh.dev.0, SOAPY_SDR_RX, 0, ppm as f64) };
            }
        }
    }

    fn set_antenna(&mut self, name: &str) -> bool {
        self.antenna = name.trim().to_string();
        // (back to the driver's choice, or one it does not list: opened again)
        let (Some(sh), Ok(api)) = (&self.shared, api()) else { return false };
        if self.antenna.is_empty() || !self.antennas.contains(&self.antenna) {
            return false;
        }
        let now = {
            let _g = sh.ctrl.lock().unwrap();
            self.select_antenna(api, sh.dev.0);
            Self::antenna_in_use(api, sh.dev.0)
        };
        let done = now.as_ref() == Some(&self.antenna);
        self.antenna_now = now;
        sh.level.restart();
        if done {
            log::info!("SoapySDR: antenna {}", self.antenna);
        }
        done
    }
}

impl Drop for SoapySdr {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fall_while_opening_holds_soapysdr_until_tried_again() {
        let dir = std::env::temp_dir().join(format!("magicdab-soapy-guard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("soapysdr-guard");
        // (the program fell while opening it)
        std::fs::write(&file, "opening \"driver=sdrplay\"").unwrap();
        assert_eq!(guard::init(&dir).as_deref(), Some("opening \"driver=sdrplay\""));
        assert!(guard::held().is_some());
        // held at the starts after it too
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "held: opening \"driver=sdrplay\"");
        assert_eq!(guard::init(&dir).as_deref(), Some("opening \"driver=sdrplay\""));
        // not opened, not searched, the marks kept
        let mut dev = SoapySdr::new("driver=sdrplay".into(), false, String::new());
        let e = dev.open(200_000_000, Arc::new(|_: &[Complex32]| {}));
        assert!(e.is_err());
        assert!(enumerate().is_empty());
        guard::unmark();
        assert!(file.exists());
        guard::release();
        assert!(guard::held().is_none() && !file.exists());
        guard::mark("searching for receivers");
        assert!(file.exists());
        guard::unmark();
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_rsp1a_table_climbs_two_db_at_a_time() {
        // RSP1A in Band III: RFGR 0..9, IFGR 20..59
        let t = reduction_table(Range { minimum: 0.0, maximum: 9.0, step: 1.0 }, Range { minimum: 20.0, maximum: 59.0, step: 1.0 });
        assert_eq!(t.first().unwrap().gain, Gain::Reduction { rfgr: 7, ifgr: 56 });
        assert_eq!(t.last().unwrap().gain, Gain::Reduction { rfgr: 0, ifgr: 20 });
        assert!(t.windows(2).all(|w| w[1].db > w[0].db), "gains rise");
        assert!(t.windows(2).all(|w| w[1].db - w[0].db <= 2.0 + 1e-3), "2 dB steps");
        assert_eq!((t.first().unwrap().db, t.last().unwrap().db), (0.0, 78.0));
        // all in the driver's ranges
        assert!(t.iter().all(|s| matches!(s.gain, Gain::Reduction { rfgr, ifgr } if rfgr <= 7 && (20..=59).contains(&ifgr))));
    }

    #[test]
    fn a_model_with_fewer_lna_states_still_gets_a_rising_table() {
        let t = reduction_table(Range { minimum: 0.0, maximum: 4.0, step: 1.0 }, Range { minimum: 20.0, maximum: 59.0, step: 1.0 });
        assert!(t.len() > 10);
        assert!(t.windows(2).all(|w| w[1].db > w[0].db));
        assert!(t.iter().all(|s| matches!(s.gain, Gain::Reduction { rfgr, .. } if rfgr <= 4)));
    }

    #[test]
    fn other_drivers_step_through_their_overall_range() {
        let t = overall_table(Range { minimum: 0.0, maximum: 49.6, step: 0.0 });
        assert_eq!(t.first().unwrap().db, 0.0);
        assert_eq!(t.last().unwrap().db, 49.6);
        assert!(t.windows(2).all(|w| w[1].db > w[0].db));
        assert_eq!(overall_table(Range { minimum: 10.0, maximum: 10.0, step: 1.0 }).len(), 1);
    }

    fn rates(list: &[f64]) -> Vec<Range> {
        list.iter().map(|&r| Range { minimum: r, maximum: r, step: 0.0 }).collect()
    }

    #[test]
    fn an_airspy_runs_at_its_lowest_rate_converted_here() {
        // Mini (as its firmware lists them) and R2
        assert_eq!(choose_rate("Airspy", &rates(&[6e6, 3e6])), Ok(Rate::Converted(3_000_000)));
        assert_eq!(choose_rate("Airspy", &rates(&[10e6, 2.5e6])), Ok(Rate::Converted(2_500_000)));
        assert_eq!(choose_rate("Airspy", &rates(&[10e6, 6e6, 3e6])), Ok(Rate::Converted(3_000_000)));
    }

    #[test]
    fn a_receiver_with_2048_ks_runs_at_it() {
        assert_eq!(choose_rate("x", &rates(&[1e6, 2.048e6, 8e6])), Ok(Rate::Native));
        // a range without steps, one with steps 2.048 MS/s is on, a driver that lists nothing
        assert_eq!(choose_rate("x", &[Range { minimum: 250e3, maximum: 3.2e6, step: 0.0 }]), Ok(Rate::Native));
        assert_eq!(choose_rate("x", &[Range { minimum: 1e6, maximum: 10e6, step: 8e3 }]), Ok(Rate::Native));
        assert_eq!(choose_rate("x", &[]), Ok(Rate::Native));
        // steps that miss it: the next one up
        assert_eq!(choose_rate("x", &[Range { minimum: 1e6, maximum: 10e6, step: 100e3 }]), Ok(Rate::Converted(2_100_000)));
    }

    #[test]
    fn a_receiver_too_narrow_for_dab_is_refused_with_its_widest_rate() {
        let e = choose_rate("AirspyHF", &rates(&[912e3, 768e3, 456e3])).unwrap_err();
        assert!(e.contains("at most 0.912 MS/s"), "{e}");
        let e = choose_rate("x", &rates(&[2_049_001.0])).unwrap_err();
        assert!(e.contains("2.049 MS/s"), "{e}");
    }

    #[test]
    fn the_airspy_table_climbs_its_presets() {
        let t = airspy_table();
        assert_eq!(t.len(), 22);
        assert_eq!(t.first().unwrap().gain, Gain::Stages([0, 0, 4]));
        assert_eq!(t.last().unwrap().gain, Gain::Stages([14, 12, 13]));
        assert!(t.windows(2).all(|w| w[1].db > w[0].db), "gains rise");
        // (the R820T scale of an RTL-SDR: about -9 to 65 dB, the default about 40 dB)
        assert!((-10.0..-8.0).contains(&t[0].db) && (64.0..66.0).contains(&t[21].db), "{} {}", t[0].db, t[21].db);
        let tenths: Vec<i32> = t.iter().map(|s| (s.db * 10.0).round() as i32).collect();
        assert!((35.0..45.0).contains(&t[default_gain_index(&tenths)].db));
    }
}
