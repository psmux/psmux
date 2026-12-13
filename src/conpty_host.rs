//! The `conpty-host` server option: which console host serves the panes.
//!
//! The inbox conhost renders a pseudo console on a 16 ms frame, so every
//! keystroke a shell like PSReadLine echoes in two console calls waits one
//! frame (measured 15.9 ms at the pipe, no psmux in the path). OpenConsole
//! 1.22 and newer, the console host Windows Terminal and VS Code ship, passes
//! the writes through (about 1 ms at the pipe, 3 ms through psmux).
//!
//! psmux does not ship OpenConsole (owner decision, 2026-09-24). This option
//! lets a user who already has a Microsoft signed `conpty.dll` +
//! `OpenConsole.exe` pair use it:
//!
//! * `inbox` (the default): the system ConPTY in kernel32. Nothing here runs:
//!   no file is probed, no DLL is loaded, panes spawn exactly as before.
//! * `auto`: look for a pair where VS Code style apps keep node-pty's copy,
//!   check it, and use the newest one that passes.
//! * a directory: check the pair in it and use it.
//!
//! A pair is used only when BOTH files are there, both carry a file version of
//! at least [`MIN_VERSION`], and both have a valid Authenticode signature by
//! Microsoft Corporation (WinVerifyTrust, no network). Anything else falls
//! back to the inbox host, and `#{conpty_host_reason}` says why.
//!
//! `PSMUX_CONPTY_DIR` (the older opt in) keeps working unchanged and wins
//! over the option whenever it is set.
//!
//! The choice is made when the server has read its startup config, and again
//! when a warm standby is claimed (it rereads the config). Both are moments
//! with no user pane yet: the input routing that depends on the host
//! (`input::pane_host_is_supplied`) is per server, so a running server never
//! mixes hosts. A runtime `set -s conpty-host ...` is stored and shown, and
//! takes effect for the next server.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The option's name.
pub const OPTION: &str = "conpty-host";

/// The oldest OpenConsole that passes keystrokes through without the 16 ms
/// frame (Windows Terminal 1.22 is where the pseudo console renderer was
/// replaced).
pub const MIN_VERSION: (u16, u16) = (1, 22);

/// The subject a valid signature must name.
pub const MICROSOFT_SIGNER: &str = "Microsoft Corporation";

/// The folders under an Electron app's `resources\app` that can hold
/// node-pty. Electron apps pack `node_modules` into `node_modules.asar` and
/// put what has to stay a real file on disk (native modules, DLLs, EXEs)
/// beside it in `node_modules.asar.unpacked`, which is where VS Code 1.149
/// keeps node-pty; its plain `node_modules` holds a few other packages only.
/// An app that does not pack keeps node-pty in `node_modules`.
const NODE_MODULES_DIRS: &[&str] = &["node_modules.asar.unpacked", "node_modules"];

/// Where node-pty keeps its conpty.dll + OpenConsole.exe inside one of
/// [`NODE_MODULES_DIRS`].
const NODE_PTY_CONPTY: &[&str] = &["node-pty", "build", "Release", "conpty"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setting {
    Inbox,
    Auto,
    Dir(PathBuf),
}

/// Parse the option value. Empty, `inbox` and `default` are the inbox host;
/// `auto` searches; anything else is a directory (quotes around it dropped).
pub fn parse_setting(value: &str) -> Setting {
    let v = value.trim();
    let v = if v.len() >= 2 && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\''))) {
        &v[1..v.len() - 1]
    } else {
        v
    };
    if v.is_empty() || v.eq_ignore_ascii_case("inbox") || v.eq_ignore_ascii_case("default") {
        Setting::Inbox
    } else if v.eq_ignore_ascii_case("auto") {
        Setting::Auto
    } else {
        Setting::Dir(PathBuf::from(v))
    }
}

/// The install roots `auto` searches under.
#[derive(Debug, Clone, Default)]
pub struct Roots {
    pub local_app_data: Option<PathBuf>,
    pub program_files: Option<PathBuf>,
    pub program_files_x86: Option<PathBuf>,
}

impl Roots {
    pub fn from_env() -> Self {
        let get = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        Roots {
            local_app_data: get("LOCALAPPDATA"),
            program_files: get("ProgramFiles"),
            program_files_x86: get("ProgramFiles(x86)"),
        }
    }
}

/// The app folders `auto` looks in, in order: per user installs first (what
/// the VS Code installer does by default), then per machine.
pub fn app_dirs(roots: &Roots) -> Vec<(&'static str, PathBuf)> {
    const APPS: &[(&str, &str)] = &[
        ("VS Code", "Microsoft VS Code"),
        ("VS Code Insiders", "Microsoft VS Code Insiders"),
        ("Cursor", "cursor"),
    ];
    let mut out = Vec::new();
    for (label, folder) in APPS {
        if let Some(l) = &roots.local_app_data {
            out.push((*label, l.join("Programs").join(folder)));
        }
        for pf in [&roots.program_files, &roots.program_files_x86].into_iter().flatten() {
            out.push((*label, pf.join(folder)));
        }
    }
    out
}

/// The pair folders node-pty can have under `app_resources_parent`, one per
/// entry of [`NODE_MODULES_DIRS`].
fn node_pty_dirs(app_resources_parent: &Path) -> Vec<PathBuf> {
    let app = app_resources_parent.join("resources").join("app");
    NODE_MODULES_DIRS
        .iter()
        .map(|m| NODE_PTY_CONPTY.iter().fold(app.join(m), |p, c| p.join(c)))
        .collect()
}

/// The candidate pair directories under the existing app folders: the classic
/// layout `<app>\resources\app\...` and the versioned one newer VS Code builds
/// use, `<app>\<commit>\resources\app\...` (several can sit side by side for a
/// moment during an update), each with node-pty in `node_modules.asar.unpacked`
/// or `node_modules`. Only directories that hold both files are returned;
/// checking them is [`evaluate_pair`]'s job.
pub fn candidate_dirs(roots: &Roots) -> Vec<(&'static str, PathBuf)> {
    let mut out: Vec<(&'static str, PathBuf)> = Vec::new();
    let mut push = |label: &'static str, d: PathBuf| {
        if has_pair_files(&d) && !out.iter().any(|(_, o)| same_path(o, &d)) {
            out.push((label, d));
        }
    };
    for (label, app) in app_dirs(roots) {
        if !app.is_dir() {
            continue;
        }
        for d in node_pty_dirs(&app) {
            push(label, d);
        }
        let mut subs: Vec<PathBuf> = match std::fs::read_dir(&app) {
            Ok(rd) => rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect(),
            Err(_) => Vec::new(),
        };
        subs.sort();
        for sub in subs {
            for d in node_pty_dirs(&sub) {
                push(label, d);
            }
        }
    }
    out
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str().to_string_lossy().eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
}

pub fn has_pair_files(dir: &Path) -> bool {
    dir.join("conpty.dll").is_file() && dir.join("OpenConsole.exe").is_file()
}

/// A file version, major.minor.build.revision.
pub type Version = (u16, u16, u16, u16);

pub fn version_text(v: Version) -> String {
    format!("{}.{}.{}.{}", v.0, v.1, v.2, v.3)
}

/// What [`evaluate_pair`] needs to know about one file. The real one reads
/// the version resource and runs WinVerifyTrust; tests hand in fakes.
pub trait Inspect {
    /// The file version, `None` when the file has no version resource.
    fn version(&self, file: &Path) -> Option<Version>;
    /// `Ok(signer subject)` for a valid, trusted Authenticode signature
    /// chained to a Microsoft root, `Err(why)` otherwise. `held` is the
    /// file, open and locked by [`hold_file`]: the real check reads THAT
    /// handle, so what is verified is what is later loaded.
    fn signer(&self, file: &Path, held: &Held) -> Result<String, String>;
}

/// One pair file, open for reading with sharing for READ only, so while it is
/// held nobody can write it, delete it, rename it, or rename any folder above
/// it (NTFS refuses to rename a directory with a child open without
/// FILE_SHARE_DELETE). That closes the window between the signature check and
/// the load, and keeps OpenConsole.exe, which conpty.dll starts again for
/// every new pane, the same file for as long as the server uses the pair.
#[derive(Debug)]
pub struct Held {
    /// The file's final path from its handle (`\\?\C:\...`), links and
    /// junctions resolved. conpty.dll is loaded by this path.
    pub final_path: PathBuf,
    #[allow(dead_code)]
    file: std::fs::File,
}

impl Held {
    #[cfg(windows)]
    pub fn raw_handle(&self) -> isize {
        use std::os::windows::io::AsRawHandle;
        self.file.as_raw_handle() as isize
    }
}

/// Open `file` locked (see [`Held`]). A reparse point is followed: the lock is
/// on the target, and `final_path` names it.
pub fn hold_file(file: &Path) -> Result<Held, String> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0x0000_0001); // FILE_SHARE_READ only
    }
    let f = o.open(file).map_err(|e| format!("cannot open it locked ({})", e))?;
    if !f.metadata().map(|m| m.is_file()).unwrap_or(false) {
        return Err("is not a file".into());
    }
    let final_path = final_path_of(&f).unwrap_or_else(|| file.to_path_buf());
    Ok(Held { final_path, file: f })
}

#[cfg(windows)]
fn final_path_of(f: &std::fs::File) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut buf = vec![0u16; 1024];
    loop {
        let n = unsafe { GetFinalPathNameByHandleW(f.as_raw_handle() as _, buf.as_mut_ptr(), buf.len() as u32, 0) } as usize;
        if n == 0 {
            return None;
        }
        if n < buf.len() {
            return Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])));
        }
        buf.resize(n + 1, 0);
    }
}

#[cfg(not(windows))]
fn final_path_of(_f: &std::fs::File) -> Option<PathBuf> {
    None
}

/// A pair that passed [`evaluate_pair`], its files still held.
#[derive(Debug)]
pub struct Pair {
    /// conpty.dll's file version.
    pub version: Version,
    /// conpty.dll's final path, what gets loaded.
    pub dll: PathBuf,
    /// conpty.dll and OpenConsole.exe, locked.
    pub held: Vec<Held>,
}

/// Check one pair directory. `Ok(pair)` when both files are present, at
/// least `min`, and signed by Microsoft, both still open and locked;
/// `Err(reason)` otherwise. The directory must be an absolute path (a
/// relative one would depend on the server's working directory), and both
/// files must sit in the same final directory (conpty.dll starts the
/// OpenConsole.exe beside its own module).
pub fn evaluate_pair(dir: &Path, inspect: &dyn Inspect, min: (u16, u16)) -> Result<Pair, String> {
    if !dir.is_absolute() {
        return Err("not an absolute path".into());
    }
    let mut dll_version = None;
    let mut held: Vec<Held> = Vec::new();
    for name in ["conpty.dll", "OpenConsole.exe"] {
        let f = dir.join(name);
        if !f.is_file() {
            return Err(format!("{} missing", name));
        }
        let h = hold_file(&f).map_err(|e| format!("{} {}", name, e))?;
        let v = inspect.version(&h.final_path).ok_or_else(|| format!("{} has no file version", name))?;
        if (v.0, v.1) < min {
            return Err(format!("{} {} is older than {}.{}", name, version_text(v), min.0, min.1));
        }
        match inspect.signer(&h.final_path, &h) {
            Ok(s) if s == MICROSOFT_SIGNER => {}
            Ok(s) => return Err(format!("{} is signed by {:?}, not {}", name, s, MICROSOFT_SIGNER)),
            Err(e) => return Err(format!("{} signature: {}", name, e)),
        }
        if name == "conpty.dll" {
            dll_version = Some(v);
        }
        held.push(h);
    }
    let parent_of = |h: &Held| h.final_path.parent().map(Path::to_path_buf);
    if !same_opt_path(parent_of(&held[0]).as_deref(), parent_of(&held[1]).as_deref()) {
        return Err("conpty.dll and OpenConsole.exe resolve to different folders".into());
    }
    let version = dll_version.ok_or_else(|| "conpty.dll has no file version".to_string())?;
    Ok(Pair { version, dll: held[0].final_path.clone(), held })
}

/// The held files of a chosen pair. Clone and equality ignore them (two
/// resolutions are equal when they choose the same thing).
#[derive(Debug, Clone, Default)]
pub struct HeldFiles(pub Option<std::sync::Arc<Vec<Held>>>);

impl PartialEq for HeldFiles {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for HeldFiles {}

/// The outcome of resolving the option.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Resolution {
    /// The pair directory to load, `None` for the inbox host.
    pub dir: Option<PathBuf>,
    /// conpty.dll's final path inside `dir`, what gets loaded.
    pub dll: Option<PathBuf>,
    pub version: Option<Version>,
    /// One line for `#{conpty_host_reason}`.
    pub reason: String,
    /// The chosen pair's files, locked until the process ends once loaded.
    pub held: HeldFiles,
}

impl Resolution {
    fn inbox(reason: String) -> Self {
        Resolution { reason, ..Default::default() }
    }
    fn chose(dir: PathBuf, pair: Pair, reason: String) -> Self {
        Resolution { dir: Some(dir), dll: Some(pair.dll), version: Some(pair.version), reason, held: HeldFiles(Some(std::sync::Arc::new(pair.held))) }
    }
}

/// Decide what a setting resolves to. Pure apart from what `inspect` and the
/// file system under `roots` say. `env_dir` is `PSMUX_CONPTY_DIR`, which wins.
pub fn resolve(setting: &Setting, env_dir: Option<&Path>, roots: &Roots, inspect: &dyn Inspect, min: (u16, u16)) -> Resolution {
    if let Some(d) = env_dir {
        return Resolution::inbox(format!("PSMUX_CONPTY_DIR={} chooses the host", d.display()));
    }
    match setting {
        Setting::Inbox => Resolution::inbox("conpty-host is inbox".into()),
        Setting::Dir(d) => match evaluate_pair(d, inspect, min) {
            Ok(p) => {
                let reason = format!("conpty-host {} (OpenConsole {})", d.display(), version_text(p.version));
                Resolution::chose(d.clone(), p, reason)
            }
            Err(e) => Resolution::inbox(format!("conpty-host {} refused: {}; using inbox", d.display(), e)),
        },
        Setting::Auto => {
            let mut best: Option<(&'static str, PathBuf, Pair)> = None;
            let mut refused: Vec<String> = Vec::new();
            for (label, d) in candidate_dirs(roots) {
                match evaluate_pair(&d, inspect, min) {
                    Ok(p) => {
                        if best.as_ref().map_or(true, |(_, _, b)| p.version > b.version) {
                            best = Some((label, d, p));
                        }
                    }
                    Err(e) => refused.push(format!("{} ({})", d.display(), e)),
                }
            }
            match best {
                Some((label, d, p)) => {
                    let reason = format!("auto picked {} OpenConsole {} at {}", label, version_text(p.version), d.display());
                    Resolution::chose(d, p, reason)
                }
                None if refused.is_empty() => Resolution::inbox("auto found no conpty.dll + OpenConsole.exe pair; using inbox".into()),
                None => Resolution::inbox(format!("auto refused {}; using inbox", refused.join("; "))),
            }
        }
    }
}

/// What this server chose, for the format variables. `None` until the option
/// has been resolved to something other than inbox at least once.
static STATUS: Mutex<Option<Resolution>> = Mutex::new(None);

/// Every pair this process loaded, its files held until the process exits.
static HELD: Mutex<Vec<std::sync::Arc<Vec<Held>>>> = Mutex::new(Vec::new());

/// The setting the server resolved with last (`None`: never resolved, which
/// is the inbox default).
static RESOLVED_SETTING: Mutex<Option<Setting>> = Mutex::new(None);

fn env_conpty_dir() -> Option<PathBuf> {
    std::env::var_os("PSMUX_CONPTY_DIR").filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The minimum version, which `PSMUX_TEST_CONPTY_HOST_MIN_VERSION=major.minor`
/// raises for the refusal tests (a signed pair older than 1.22 is not
/// published any more). Read only while resolving a non inbox setting.
fn min_version() -> (u16, u16) {
    std::env::var("PSMUX_TEST_CONPTY_HOST_MIN_VERSION")
        .ok()
        .and_then(|v| {
            let mut it = v.trim().split('.');
            Some((it.next()?.parse().ok()?, it.next().unwrap_or("0").parse().ok()?))
        })
        .unwrap_or(MIN_VERSION)
}

/// The current option value from the server's state.
pub fn setting_of(app: &crate::types::AppState) -> Setting {
    parse_setting(app.builtin_text_options.get(OPTION).map(String::as_str).unwrap_or(""))
}

/// Apply `setting` to this process: resolve it and point new pseudo consoles
/// at the chosen host. Returns true when the host new panes get CHANGED, so
/// the caller must respawn panes created before (the boot pane, a standby's
/// window 0 and its spares).
///
/// The inbox setting on a server that never chose anything else returns false
/// at once without touching anything: that is every server that leaves the
/// option alone.
pub fn apply(setting: &Setting) -> bool {
    let previous = RESOLVED_SETTING.lock().ok().and_then(|g| g.clone());
    if *setting == Setting::Inbox && previous.is_none() {
        return false;
    }
    if previous.as_ref() == Some(setting) && *setting == Setting::Inbox {
        return false;
    }
    // A standby being claimed with the setting it booted with keeps its pair
    // while both files are still there (about 11 ms of signature checks saved
    // on the claim). An update that removed the folder (VS Code deletes the
    // old commit folder) resolves again.
    if previous.as_ref() == Some(setting) {
        if let Some(d) = current_dir() {
            if has_pair_files(&d) {
                return false;
            }
        }
    }
    let before = current_dir();
    let res = resolve_now(setting);
    #[cfg(windows)]
    {
        // Load conpty.dll by the final path of the handle that was verified
        // and is still held, so the module mapped is the file checked.
        let r = match (res.dir.as_deref(), res.dll.as_deref()) {
            (Some(d), Some(dll)) => portable_pty::win::use_conpty_pair(d, dll),
            _ => Ok(()),
        };
        let res = match r {
            Ok(()) => res,
            Err(e) => Resolution::inbox(format!("{}; could not load it ({}); using inbox", res.reason, e)),
        };
        if res.dir.is_none() {
            portable_pty::win::clear_conpty_option();
        }
        // The loaded pair's files stay locked for the life of the process:
        // the module is never unloaded, and conpty.dll starts the
        // OpenConsole.exe beside it again for every pane.
        if let Some(h) = res.held.0.clone() {
            if let Ok(mut g) = HELD.lock() {
                g.push(h);
            }
        }
        if let Ok(mut g) = STATUS.lock() {
            *g = Some(res);
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(mut g) = STATUS.lock() {
            *g = Some(res);
        }
    }
    if let Ok(mut g) = RESOLVED_SETTING.lock() {
        *g = Some(setting.clone());
    }
    let after = current_dir();
    !same_opt_path(before.as_deref(), after.as_deref())
}

fn same_opt_path(a: Option<&Path>, b: Option<&Path>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => same_path(a, b),
        _ => false,
    }
}

fn resolve_now(setting: &Setting) -> Resolution {
    #[cfg(windows)]
    {
        resolve(setting, env_conpty_dir().as_deref(), &Roots::from_env(), &win::Win32Inspect, min_version())
    }
    #[cfg(not(windows))]
    {
        let _ = setting;
        Resolution::inbox("conpty-host applies to Windows only".into())
    }
}

/// The directory of the conpty.dll new panes get, `None` for the inbox host.
pub fn current_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        portable_pty::win::conpty_loaded_dir()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// `#{conpty_host}`: `openconsole` or `inbox`.
pub fn host_name() -> &'static str {
    if current_dir().is_some() { "openconsole" } else { "inbox" }
}

/// `#{conpty_host_path}`: the pair directory, empty for inbox.
pub fn host_path() -> String {
    current_dir().map(|d| d.display().to_string()).unwrap_or_default()
}

/// `#{conpty_host_version}`: the conpty.dll file version, empty for inbox.
pub fn host_version() -> String {
    if current_dir().is_none() {
        return String::new();
    }
    if let Some(v) = STATUS.lock().ok().and_then(|g| g.as_ref().and_then(|r| r.version)) {
        return version_text(v);
    }
    #[cfg(windows)]
    {
        current_dir().and_then(|d| win::Win32Inspect.version(&d.join("conpty.dll"))).map(version_text).unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        String::new()
    }
}

/// `#{conpty_host_reason}`: why the server has the host it has.
pub fn host_reason() -> String {
    if let Some(r) = STATUS.lock().ok().and_then(|g| g.as_ref().map(|r| r.reason.clone())) {
        return r;
    }
    match env_conpty_dir() {
        Some(d) if current_dir().is_some() => format!("PSMUX_CONPTY_DIR={}", d.display()),
        Some(d) => format!("PSMUX_CONPTY_DIR={} could not be loaded; using inbox", d.display()),
        None => "conpty-host is inbox".into(),
    }
}

#[cfg(windows)]
pub mod win {
    //! WinVerifyTrust and the version resource, loaded from System32 only
    //! when a non inbox setting is resolved, so a server that leaves the
    //! option alone never maps wintrust.dll, crypt32.dll or version.dll.
    use super::{Held, Inspect, Version};
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Security::Cryptography::{
        CERT_CHAIN_CONTEXT, CERT_CHAIN_POLICY_MICROSOFT_ROOT, CERT_CHAIN_POLICY_PARA, CERT_CHAIN_POLICY_STATUS, CERT_CONTEXT,
        CERT_NAME_SIMPLE_DISPLAY_TYPE, MICROSOFT_ROOT_CERT_CHAIN_POLICY_CHECK_APPLICATION_ROOT_FLAG,
    };
    use windows_sys::Win32::Security::WinTrust::{
        CRYPT_PROVIDER_SGNR, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA,
        WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOKE_NONE,
        WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    };
    use windows_sys::Win32::Storage::FileSystem::VS_FIXEDFILEINFO;

    type WinVerifyTrustFn = unsafe extern "system" fn(isize, *mut windows_sys::core::GUID, *mut c_void) -> i32;
    type ProvDataFn = unsafe extern "system" fn(HANDLE) -> *mut c_void;
    type ProvSignerFn = unsafe extern "system" fn(*mut c_void, u32, i32, u32) -> *mut CRYPT_PROVIDER_SGNR;
    type CertNameFn = unsafe extern "system" fn(*const CERT_CONTEXT, u32, u32, *const c_void, *mut u16, u32) -> u32;
    type VerSizeFn = unsafe extern "system" fn(*const u16, *mut u32) -> u32;
    type VerInfoFn = unsafe extern "system" fn(*const u16, u32, u32, *mut c_void) -> i32;
    type VerQueryFn = unsafe extern "system" fn(*const c_void, *const u16, *mut *mut c_void, *mut u32) -> i32;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// `name!func` from System32, as a raw pointer.
    fn proc(dll: &str, func: &[u8]) -> Option<*mut c_void> {
        let w = wide(std::ffi::OsStr::new(dll));
        let m = unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if m.is_null() {
            return None;
        }
        let p = unsafe { GetProcAddress(m, func.as_ptr()) };
        (!p.is_null()).then_some(p)
    }

    type ChainPolicyFn = unsafe extern "system" fn(
        windows_sys::core::PCSTR,
        *const CERT_CHAIN_CONTEXT,
        *const CERT_CHAIN_POLICY_PARA,
        *mut CERT_CHAIN_POLICY_STATUS,
    ) -> i32;

    /// CERT_CHAIN_POLICY_MICROSOFT_ROOT with the application root (Microsoft
    /// Root Certificate Authority 2011, which signs Windows Terminal, VS Code
    /// and the conpty nuget) accepted.
    fn microsoft_root(policy: ChainPolicyFn, chain: *mut CERT_CHAIN_CONTEXT) -> bool {
        if chain.is_null() {
            return false;
        }
        let mut para: CERT_CHAIN_POLICY_PARA = unsafe { std::mem::zeroed() };
        para.cbSize = std::mem::size_of::<CERT_CHAIN_POLICY_PARA>() as u32;
        para.dwFlags = MICROSOFT_ROOT_CERT_CHAIN_POLICY_CHECK_APPLICATION_ROOT_FLAG;
        let mut status: CERT_CHAIN_POLICY_STATUS = unsafe { std::mem::zeroed() };
        status.cbSize = std::mem::size_of::<CERT_CHAIN_POLICY_STATUS>() as u32;
        let ok = unsafe { policy(CERT_CHAIN_POLICY_MICROSOFT_ROOT, chain, &para, &mut status) };
        ok != 0 && status.dwError == 0
    }

    pub struct Win32Inspect;

    impl Inspect for Win32Inspect {
        fn version(&self, file: &Path) -> Option<Version> {
            let size_fn: VerSizeFn = unsafe { std::mem::transmute(proc("version.dll", b"GetFileVersionInfoSizeW\0")?) };
            let info_fn: VerInfoFn = unsafe { std::mem::transmute(proc("version.dll", b"GetFileVersionInfoW\0")?) };
            let query_fn: VerQueryFn = unsafe { std::mem::transmute(proc("version.dll", b"VerQueryValueW\0")?) };
            let path = wide(file.as_os_str());
            let mut h = 0u32;
            let n = unsafe { size_fn(path.as_ptr(), &mut h) };
            if n == 0 {
                return None;
            }
            let mut buf = vec![0u8; n as usize];
            if unsafe { info_fn(path.as_ptr(), 0, n, buf.as_mut_ptr() as *mut c_void) } == 0 {
                return None;
            }
            let root: Vec<u16> = "\\\0".encode_utf16().collect();
            let mut p: *mut c_void = std::ptr::null_mut();
            let mut len = 0u32;
            if unsafe { query_fn(buf.as_ptr() as *const c_void, root.as_ptr(), &mut p, &mut len) } == 0
                || p.is_null()
                || (len as usize) < std::mem::size_of::<VS_FIXEDFILEINFO>()
            {
                return None;
            }
            let fi = unsafe { std::ptr::read_unaligned(p as *const VS_FIXEDFILEINFO) };
            if fi.dwSignature != 0xFEEF_04BD {
                return None;
            }
            Some((
                (fi.dwFileVersionMS >> 16) as u16,
                (fi.dwFileVersionMS & 0xFFFF) as u16,
                (fi.dwFileVersionLS >> 16) as u16,
                (fi.dwFileVersionLS & 0xFFFF) as u16,
            ))
        }

        fn signer(&self, file: &Path, held: &Held) -> Result<String, String> {
            let verify: WinVerifyTrustFn = unsafe {
                std::mem::transmute(proc("wintrust.dll", b"WinVerifyTrust\0").ok_or("wintrust.dll unavailable")?)
            };
            let prov_data: ProvDataFn = unsafe {
                std::mem::transmute(proc("wintrust.dll", b"WTHelperProvDataFromStateData\0").ok_or("wintrust.dll unavailable")?)
            };
            let prov_signer: ProvSignerFn = unsafe {
                std::mem::transmute(proc("wintrust.dll", b"WTHelperGetProvSignerFromChain\0").ok_or("wintrust.dll unavailable")?)
            };
            let cert_name: CertNameFn = unsafe {
                std::mem::transmute(proc("crypt32.dll", b"CertGetNameStringW\0").ok_or("crypt32.dll unavailable")?)
            };
            let chain_policy: ChainPolicyFn = unsafe {
                std::mem::transmute(proc("crypt32.dll", b"CertVerifyCertificateChainPolicy\0").ok_or("crypt32.dll unavailable")?)
            };
            let path = wide(file.as_os_str());
            let mut fi: WINTRUST_FILE_INFO = unsafe { std::mem::zeroed() };
            fi.cbStruct = std::mem::size_of::<WINTRUST_FILE_INFO>() as u32;
            fi.pcwszFilePath = path.as_ptr();
            // Verify the held handle itself: the bytes hashed are the bytes
            // of the locked file that is then loaded.
            fi.hFile = held.raw_handle() as HANDLE;
            let mut wd: WINTRUST_DATA = unsafe { std::mem::zeroed() };
            wd.cbStruct = std::mem::size_of::<WINTRUST_DATA>() as u32;
            wd.dwUIChoice = WTD_UI_NONE;
            // No revocation check and no URL retrieval: the check must never
            // wait on the network while a server starts.
            wd.fdwRevocationChecks = WTD_REVOKE_NONE;
            wd.dwProvFlags = WTD_CACHE_ONLY_URL_RETRIEVAL;
            wd.dwUnionChoice = WTD_CHOICE_FILE;
            wd.Anonymous.pFile = &mut fi;
            wd.dwStateAction = WTD_STATEACTION_VERIFY;
            let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
            let status = unsafe { verify(-1, &mut action, &mut wd as *mut WINTRUST_DATA as *mut c_void) };
            let result = if status != 0 {
                Err(match status as u32 {
                    0x800B_0100 => "not signed".to_string(),
                    0x8009_6010 => "hash mismatch (file was modified)".to_string(),
                    0x800B_0109 => "untrusted root".to_string(),
                    0x800B_0101 => "certificate expired".to_string(),
                    s => format!("WinVerifyTrust 0x{:08X}", s),
                })
            } else {
                let data = unsafe { prov_data(wd.hWVTStateData) };
                let sgnr = if data.is_null() { std::ptr::null_mut() } else { unsafe { prov_signer(data, 0, 0, 0) } };
                if sgnr.is_null() || unsafe { (*sgnr).csCertChain } == 0 || unsafe { (*sgnr).pasCertChain }.is_null() {
                    Err("no signer certificate".to_string())
                } else if !microsoft_root(chain_policy, unsafe { (*sgnr).pChainContext }) {
                    // A trusted chain is not enough: the subject name alone
                    // could come from any public CA. The chain must end in a
                    // Microsoft root (the product roots, 2011 included).
                    Err("the certificate chain does not end in a Microsoft root".to_string())
                } else {
                    let cert = unsafe { (*(*sgnr).pasCertChain).pCert };
                    let mut name = [0u16; 256];
                    let n = unsafe { cert_name(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, std::ptr::null(), name.as_mut_ptr(), name.len() as u32) };
                    if n <= 1 {
                        Err("signer has no name".to_string())
                    } else {
                        Ok(String::from_utf16_lossy(&name[..(n - 1) as usize]))
                    }
                }
            };
            wd.dwStateAction = WTD_STATEACTION_CLOSE;
            unsafe { verify(-1, &mut action, &mut wd as *mut WINTRUST_DATA as *mut c_void) };
            result
        }
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_conpty_host_auto.rs"]
mod tests_conpty_host_auto;
