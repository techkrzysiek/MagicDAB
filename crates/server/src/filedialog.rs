//! The system's own window to choose a recording to play as the input
//! (Settings > Input device), on the program's computer: Windows only.

use std::path::Path;

/// A path as its owner knows it: without the `\\?\` that canonicalize puts
/// before a Windows path.
pub fn display_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

/// The recording chosen in the window, `None` when it was closed without one
/// (and on systems without the window). `label` names the recordings in its
/// list of kinds of files.
#[cfg(windows)]
pub fn open_recording(label: &str) -> Option<String> {
    win::open(label)
}

#[cfg(not(windows))]
pub fn open_recording(_label: &str) -> Option<String> {
    None
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    /// OPENFILENAMEW
    #[repr(C)]
    struct OpenFileName {
        struct_size: u32,
        owner: *mut c_void,
        instance: *mut c_void,
        filter: *const u16,
        custom_filter: *mut u16,
        max_custom_filter: u32,
        filter_index: u32,
        file: *mut u16,
        max_file: u32,
        file_title: *mut u16,
        max_file_title: u32,
        initial_dir: *const u16,
        title: *const u16,
        flags: u32,
        file_offset: u16,
        file_extension: u16,
        default_ext: *const u16,
        cust_data: isize,
        hook: *mut c_void,
        template_name: *const u16,
        reserved_ptr: *mut c_void,
        reserved: u32,
        flags_ex: u32,
    }

    #[link(name = "comdlg32")]
    extern "system" {
        fn GetOpenFileNameW(ofn: *mut OpenFileName) -> i32;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
        fn CoUninitialize();
    }
    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
    }

    const OFN_HIDEREADONLY: u32 = 0x4;
    const OFN_NOCHANGEDIR: u32 = 0x8;
    const OFN_PATHMUSTEXIST: u32 = 0x800;
    const OFN_FILEMUSTEXIST: u32 = 0x1000;
    const OFN_EXPLORER: u32 = 0x80000;
    const COINIT_APARTMENTTHREADED: u32 = 0x2;

    pub fn open(label: &str) -> Option<String> {
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        // pairs of a name and its patterns, the list ended by one more 0
        let mut filter = wide(&format!("{label} (*.uff, *.raw, *.iq)"));
        filter.extend(wide("*.uff;*.raw;*.iq;*.s16;*.cu8;*.cs16;*.bin"));
        filter.extend(wide("*.*"));
        filter.extend(wide("*.*"));
        filter.push(0);
        let mut file = vec![0u16; 4096];
        // (in front of the program's own window when the button was pressed there)
        let fg = unsafe { GetForegroundWindow() };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(fg, &mut pid) };
        let owner = if pid == std::process::id() { fg } else { std::ptr::null_mut() };
        // SAFETY: plain data, every pointer null until set below
        let mut ofn: OpenFileName = unsafe { std::mem::zeroed() };
        ofn.struct_size = std::mem::size_of::<OpenFileName>() as u32;
        ofn.owner = owner;
        ofn.filter = filter.as_ptr();
        ofn.filter_index = 1;
        ofn.file = file.as_mut_ptr();
        ofn.max_file = file.len() as u32;
        ofn.flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR;
        let com = unsafe { CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED) };
        let chosen = unsafe { GetOpenFileNameW(&mut ofn) } != 0;
        if com >= 0 {
            unsafe { CoUninitialize() };
        }
        if !chosen {
            return None;
        }
        let n = file.iter().position(|&c| c == 0).unwrap_or(file.len());
        Some(String::from_utf16_lossy(&file[..n]))
    }
}
