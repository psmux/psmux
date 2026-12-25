// ---------------------------------------------------------------------------
// CREATE_NO_WINDOW for background subprocesses
// ---------------------------------------------------------------------------

/// Windows `CREATE_NO_WINDOW` flag (0x08000000).
///
/// When set on `CreateProcess`, the child process does not get a console
/// window allocated by conhost.  This is the correct flag for *helper*
/// subprocesses (format `#()` expansion, `run-shell`, `if-shell`, clipboard
/// pipes, plugin scripts) that only need stdin/stdout/stderr pipes.
///
/// **Important:** PTY/ConPTY child processes and psmux server processes must
/// NOT use this flag because they need a real console session.  Those use
/// `spawn_server_hidden()` (with `CREATE_NEW_CONSOLE` + `SW_HIDE`) instead.
///
/// On non-Windows platforms this is a no-op.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

/// Extension trait that adds `.hide_window()` to `std::process::Command`.
///
/// Call this on any `Command` that spawns a background helper process.
/// On Windows it sets `CREATE_NO_WINDOW` so no cmd.exe / conhost.exe
/// window flashes on screen.  On other platforms it does nothing.
///
/// # Example
/// ```ignore
/// use crate::platform::HideWindowCommandExt;
/// std::process::Command::new("cmd")
///     .args(["/C", "echo hello"])
///     .hide_window()
///     .output();
/// ```
pub trait HideWindowCommandExt {
    fn hide_window(&mut self) -> &mut Self;
}

#[cfg(windows)]
impl HideWindowCommandExt for std::process::Command {
    fn hide_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        self.creation_flags(CREATE_NO_WINDOW)
    }
}

#[cfg(not(windows))]
impl HideWindowCommandExt for std::process::Command {
    fn hide_window(&mut self) -> &mut Self {
        self // no-op
    }
}

// ---------------------------------------------------------------------------

/// Escape a single argument for a Windows command line per Microsoft's
/// `CommandLineToArgvW` parsing rules (the same algorithm Rust's
/// `std::process::Command` uses internally).
///
/// Rules: an argument is wrapped in `"..."` when it is empty or contains
/// whitespace / `"`. Inside the quotes, every embedded `"` is escaped as
/// `\"`, and any backslash run that immediately precedes a `"` (including
/// the closing quote) must be doubled. Backslashes in other positions
/// pass through unchanged — important on Windows where they are the path
/// separator (e.g. `C:\Program Files\...`).
///
/// Returns the argument verbatim when no quoting is needed.
#[cfg(windows)]
pub(crate) fn escape_arg_msvcrt(arg: &str) -> String {
    let needs_quoting = arg.is_empty()
        || arg.chars().any(|c| c == ' ' || c == '\t' || c == '\n' || c == '\x0b' || c == '"');
    if !needs_quoting {
        return arg.to_string();
    }

    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes: usize = 0;
    for c in arg.chars() {
        if c == '\\' {
            backslashes += 1;
        } else if c == '"' {
            // 2N+1 backslashes followed by `"` = N literal backslashes + literal `"`
            for _ in 0..(backslashes * 2 + 1) { out.push('\\'); }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes { out.push('\\'); }
            out.push(c);
            backslashes = 0;
        }
    }
    // Closing quote: any trailing backslashes must be doubled so the
    // receiver does not see them as escaping the closing quote.
    for _ in 0..(backslashes * 2) { out.push('\\'); }
    out.push('"');
    out
}

/// Spawn a server process with a hidden console window on Windows.
///
/// Uses raw `CreateProcessW` with `STARTF_USESHOWWINDOW` + `SW_HIDE` and
/// `CREATE_NEW_CONSOLE` so that ConPTY has a real console session while the
/// window remains invisible.  This replicates the behaviour of
/// `Start-Process -WindowStyle Hidden` in PowerShell.
#[cfg(windows)]
pub fn spawn_server_hidden(exe: &std::path::Path, args: &[String]) -> std::io::Result<u32> {
    #[repr(C)]
    #[allow(non_snake_case)]
    struct STARTUPINFOW {
        cb: u32,
        lpReserved: *mut u16,
        lpDesktop: *mut u16,
        lpTitle: *mut u16,
        dwX: u32,
        dwY: u32,
        dwXSize: u32,
        dwYSize: u32,
        dwXCountChars: u32,
        dwYCountChars: u32,
        dwFillAttribute: u32,
        dwFlags: u32,
        wShowWindow: u16,
        cbReserved2: u16,
        lpReserved2: *mut u8,
        hStdInput: isize,
        hStdOutput: isize,
        hStdError: isize,
    }

    #[repr(C)]
    #[allow(non_snake_case)]
    struct PROCESS_INFORMATION {
        hProcess: isize,
        hThread: isize,
        dwProcessId: u32,
        dwThreadId: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateProcessW(
            lpApplicationName: *const u16,
            lpCommandLine: *mut u16,
            lpProcessAttributes: *const std::ffi::c_void,
            lpThreadAttributes: *const std::ffi::c_void,
            bInheritHandles: i32,
            dwCreationFlags: u32,
            lpEnvironment: *const std::ffi::c_void,
            lpCurrentDirectory: *const u16,
            lpStartupInfo: *const STARTUPINFOW,
            lpProcessInformation: *mut PROCESS_INFORMATION,
        ) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }

    const STARTF_USESHOWWINDOW: u32 = 0x00000001;
    const SW_HIDE: u16 = 0;
    const CREATE_NEW_CONSOLE: u32 = 0x00000010;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x01000000;

    // Build command line: "exe" arg1 arg2 ...
    // Each argument is escaped per Microsoft's CommandLineToArgvW rules
    // (see `escape_arg_msvcrt` below). The naive `arg.replace('"', "\\\"")`
    // approach mishandles values whose closing context is a backslash run
    // (e.g. `C:\Foo\` ends up serialised as `"C:\Foo\"` where the trailing
    // `\"` is interpreted by the receiver as an escaped quote, swallowing
    // the next argument). Issue #265.
    let mut cmdline = format!("\"{}\"", exe.display());
    for arg in args {
        cmdline.push(' ');
        cmdline.push_str(&escape_arg_msvcrt(arg));
    }
    let mut cmdline_wide: Vec<u16> = cmdline.encode_utf16().chain(std::iter::once(0)).collect();

    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    si.dwFlags = STARTF_USESHOWWINDOW;
    si.wShowWindow = SW_HIDE;

    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    // Try with CREATE_BREAKAWAY_FROM_JOB first so the server escapes the
    // parent's Job Object (e.g. sshd's kill-on-close job).  If the job
    // disallows breakaway the call fails with ERROR_ACCESS_DENIED; in
    // that case fall back without the flag.
    let base_flags = CREATE_NEW_CONSOLE | CREATE_NEW_PROCESS_GROUP;
    let mut ok = unsafe {
        CreateProcessW(
            std::ptr::null(),
            cmdline_wide.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0, // don't inherit handles
            base_flags | CREATE_BREAKAWAY_FROM_JOB,
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        )
    };

    if ok == 0 {
        // Retry without breakaway (job may disallow it)
        // Re-encode cmdline_wide since CreateProcessW may have modified it
        cmdline_wide = cmdline.encode_utf16().chain(std::iter::once(0)).collect();
        ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                cmdline_wide.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                base_flags,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            )
        };
    }

    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }

    // Capture the server PID before closing handles so callers can poll the
    // process for liveness (used by the new-session readiness gate to fail fast
    // if the server dies, instead of waiting out the readiness deadline).
    let server_pid = pi.dwProcessId;

    // Close handles – we don't need to wait for the child.
    unsafe {
        CloseHandle(pi.hProcess);
        CloseHandle(pi.hThread);
    }

    Ok(server_pid)
}

/// Return true while the process with `pid` is still running.
///
/// Used by the new-session readiness gate as a fast-fail signal: if the freshly
/// spawned server process dies (hard kill, abrupt exit, or any path that skips
/// the server's panic hook and therefore does NOT remove the .port file), the
/// client stops waiting immediately rather than blocking until the readiness
/// deadline.
///
/// Conservative by design: only reports "dead" on a positive signal. The PID
/// belongs to a server we just spawned as the SAME user, so OpenProcess with
/// SYNCHRONIZE access is granted while it is alive; a failure to open the
/// (still very young) PID is the exit signal. WaitForSingleObject(0) avoids the
/// classic GetExitCodeProcess/STILL_ACTIVE(259) ambiguity. Callers only consult
/// this AFTER a readiness check fails for the current iteration, so a healthy,
/// reachable server is never declared dead.
#[cfg(windows)]
pub fn process_is_alive(pid: u32) -> bool {
    // OpenProcess / CloseHandle use the isize handle convention shared by the
    // rest of platform.rs; WaitForSingleObject uses the *mut c_void handle to
    // match ssh_input.rs's declaration of the same symbol (avoids a cross-module
    // clashing-extern warning). The two are ABI-identical, so we cast at the
    // call site.
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> isize;
        fn WaitForSingleObject(hHandle: *mut std::ffi::c_void, dwMilliseconds: u32) -> u32;
        fn CloseHandle(handle: isize) -> i32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_TIMEOUT: u32 = 0x0000_0102;
    unsafe {
        let h = OpenProcess(SYNCHRONIZE, 0, pid);
        if h == 0 {
            // PID no longer openable -> the process has exited.
            return false;
        }
        let r = WaitForSingleObject(h as *mut std::ffi::c_void, 0);
        CloseHandle(h);
        // WAIT_TIMEOUT => handle not signaled => still running.
        // WAIT_OBJECT_0 (0) => signaled => the process has exited.
        r == WAIT_TIMEOUT
    }
}

/// A process this one started, held open so that how it ended can still be read
/// once it is gone.
pub struct ProcessWatch(#[cfg(windows)] std::os::windows::io::OwnedHandle);

impl ProcessWatch {
    #[cfg(windows)]
    pub fn open(pid: u32) -> Option<Self> {
        use std::os::windows::io::FromRawHandle;
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> isize;
        }
        const SYNCHRONIZE_AND_QUERY_LIMITED: u32 = 0x0010_0000 | 0x1000;
        let h = unsafe { OpenProcess(SYNCHRONIZE_AND_QUERY_LIMITED, 0, pid) };
        (h != 0).then(|| Self(unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(h as *mut std::ffi::c_void) }))
    }
    #[cfg(not(windows))]
    pub fn open(_pid: u32) -> Option<Self> {
        None
    }

    /// The code it exited with, `None` while it runs.
    #[cfg(windows)]
    pub fn exit_code(&self) -> Option<u32> {
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        extern "system" {
            fn WaitForSingleObject(hHandle: *mut std::ffi::c_void, dwMilliseconds: u32) -> u32;
            fn GetExitCodeProcess(hProcess: isize, lpExitCode: *mut u32) -> i32;
        }
        let h = self.0.as_raw_handle();
        let mut code = 0u32;
        unsafe {
            (WaitForSingleObject(h as *mut std::ffi::c_void, 0) == 0
                && GetExitCodeProcess(h as isize, &mut code) != 0)
                .then_some(code)
        }
    }
    #[cfg(not(windows))]
    pub fn exit_code(&self) -> Option<u32> {
        None
    }
}

/// True only on a POSITIVE sign that `pid` has exited or is exiting: a handle
/// opened and the process already has an exit status.
///
/// The strict counterpart of [`process_is_alive`], for callers where a pid that
/// cannot be opened must NOT be read as dead (a live server in another Terminal
/// Services session refuses the handle, #650). It exists for the window right
/// after a process is terminated: until the kernel finishes tearing it down it
/// is still in the process table under its image name and
/// QueryFullProcessImageNameW still answers, so a name based liveness check
/// calls it alive. Measured 2026-11-20 on 10.0.26300: after `Stop-Process
/// -Force` and Wait-Process, 2 of 90 killed servers were in exactly that state
/// (exit code 0xFFFFFFFF, still listed as psmux), and their registries were the
/// only ones a cleanup pass left behind.
///
/// The exit code, not the handle's signaled state, is the signal: the status is
/// recorded when termination starts, but the object is signaled only once every
/// thread has unwound, and a first version that waited on the handle still left
/// 3 of 20 runs with survivors in that state. A process with an exit status
/// other than STILL_ACTIVE never runs user code again. A process that is
/// running, or that exited with 259 itself, reads as not exited, which only
/// errs towards keeping a registry, as before.
#[cfg(windows)]
pub fn process_has_exited(pid: u32) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> isize;
        fn GetExitCodeProcess(hProcess: isize, lpExitCode: *mut u32) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h == 0 {
            return false; // unknown, not dead
        }
        let mut code: u32 = STILL_ACTIVE;
        let ok = GetExitCodeProcess(h, &mut code);
        CloseHandle(h);
        ok != 0 && code != STILL_ACTIVE
    }
}

#[cfg(not(windows))]
pub fn process_has_exited(_pid: u32) -> bool {
    false
}

/// A SYNCHRONIZE handle on one process, so its exit can be waited on as an
/// event instead of on a timer. Open it while the pid is known to be the
/// process meant (a pid is only a name until a handle pins it).
#[cfg(windows)]
pub struct ExitWaiter(isize);

#[cfg(windows)]
impl ExitWaiter {
    pub fn open(pid: u32) -> Option<Self> {
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> isize;
        }
        const SYNCHRONIZE: u32 = 0x0010_0000;
        // SAFETY: plain FFI call; a zero return is a failure and is not kept.
        let h = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        if h == 0 { None } else { Some(ExitWaiter(h)) }
    }

    /// Wait up to `ms` for the process to exit. True when it has.
    pub fn wait(&self, ms: u32) -> bool {
        #[link(name = "kernel32")]
        extern "system" {
            fn WaitForSingleObject(hHandle: *mut std::ffi::c_void, dwMilliseconds: u32) -> u32;
        }
        // SAFETY: the handle is owned by self and open until Drop.
        unsafe { WaitForSingleObject(self.0 as *mut std::ffi::c_void, ms) == 0 }
    }
}

#[cfg(windows)]
impl Drop for ExitWaiter {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        extern "system" {
            fn CloseHandle(handle: isize) -> i32;
        }
        // SAFETY: closes the handle this value owns, once.
        unsafe { CloseHandle(self.0) };
    }
}

#[cfg(not(windows))]
pub struct ExitWaiter;

#[cfg(not(windows))]
impl ExitWaiter {
    pub fn open(_pid: u32) -> Option<Self> {
        None
    }
    pub fn wait(&self, _ms: u32) -> bool {
        false
    }
}

#[cfg(not(windows))]
pub fn process_is_alive(_pid: u32) -> bool {
    // Non-Windows builds do not plumb the server PID into the readiness gate;
    // treat as alive so the gate falls back to the .port-vanish + deadline
    // signals rather than ever false-failing.
    true
}

/// Single-server-per-session-name lock (RAII). Holding the guard means this
/// process owns the right to be THE server for a given session name. Dropping it
/// (or the process exiting) releases the underlying Windows named mutex, which
/// the OS also auto-releases on a crash — so there is no stale-lock to reap.
#[cfg(windows)]
pub struct SessionMutex { handle: *mut std::ffi::c_void }
#[cfg(windows)]
unsafe impl Send for SessionMutex {}
#[cfg(windows)]
impl Drop for SessionMutex {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        extern "system" {
            fn ReleaseMutex(h: *mut std::ffi::c_void) -> i32;
            fn CloseHandle(h: isize) -> i32;
        }
        if !self.handle.is_null() {
            unsafe {
                // Give up ownership explicitly before closing. Closing alone frees
                // the name only when ours is the LAST handle; if any other process
                // happens to hold one open at that instant (a concurrent probe from
                // a starting server), the object outlives our close and would stay
                // owned by a thread that has moved on. Releasing first makes the
                // handover deterministic, which is what re-keying the guard across
                // a rename depends on (issue #505). Harmlessly returns 0 when this
                // thread does not own the mutex.
                ReleaseMutex(self.handle);
                CloseHandle(self.handle as isize);
            }
        }
    }
}

/// Name of the machine-wide mutex that guards one server per session base name.
///
/// Two parts carry meaning:
///
///   - the data-root tag (issue #599). The registry this guard protects is
///     rooted at `PSMUX_DATA_DIR`, but a kernel object name is machine-wide, so
///     without the root in the key two isolated registries collide on one
///     session name: the second root's `new-session -s X` is refused as a
///     duplicate of a server it cannot see, and the fixed `__warm__` name is
///     publishable by only the first root on the box. `-L` already reaches this
///     name through `port_file_base()`; the tag makes psmux's other namespace
///     mechanism agree.
///   - `base`, which is `{socket_name}__{session_name}` under `-L` and the bare
///     session name otherwise.
///
/// Backslash is the kernel-object namespace separator and must not appear in the
/// leaf name; path characters are mapped out. `Local\` scopes the object to this
/// logon session, matching the per-user scope of the data directory.
#[cfg(windows)]
pub fn session_mutex_name(base: &str) -> String {
    let sanitized: String = base.chars().map(|c| if c == '\\' || c == '/' { '_' } else { c }).collect();
    format!("Local\\psmux-session-{}-{}", crate::paths::data_root_tag(), sanitized)
}

/// Acquire the single-server lock for session `name` (P0: kill the duplicate-
/// same-name-server race). Returns `Some(guard)` when this process MAY run as
/// the server — because it now owns the mutex, or a previous owner died and left
/// it abandoned, or the FFI was unavailable (**fail-open**, so a legitimate start
/// is never blocked). Returns `None` ONLY when another LIVE process already owns
/// the name, i.e. this is a duplicate cold-spawn that must exit.
#[cfg(windows)]
pub fn acquire_session_mutex(name: &str) -> Option<SessionMutex> {
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(attrs: *const std::ffi::c_void, initial_owner: i32, name: *const u16) -> *mut std::ffi::c_void;
        fn WaitForSingleObject(h: *mut std::ffi::c_void, ms: u32) -> u32;
        fn CloseHandle(h: isize) -> i32;
    }
    const WAIT_OBJECT_0: u32 = 0x0000_0000;
    const WAIT_ABANDONED: u32 = 0x0000_0080; // prior owner died holding it -> ours now
    const WAIT_TIMEOUT: u32 = 0x0000_0102;   // another live process owns it
    let obj = session_mutex_name(name);
    let wide: Vec<u16> = obj.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
        if h.is_null() {
            return Some(SessionMutex { handle: std::ptr::null_mut() }); // fail-open
        }
        match WaitForSingleObject(h, 0) {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Some(SessionMutex { handle: h }),
            WAIT_TIMEOUT => { CloseHandle(h as isize); None }
            _ => Some(SessionMutex { handle: h }), // unknown -> fail-open
        }
    }
}

#[cfg(not(windows))]
pub struct SessionMutex;
/// Non-Windows: no cross-process named mutex plumbed; fail-open (never block a
/// legitimate start). psmux's duplicate-server race is a Windows-only concern.
#[cfg(not(windows))]
pub fn acquire_session_mutex(_name: &str) -> Option<SessionMutex> { Some(SessionMutex) }

/// Enable virtual terminal processing on Windows Console Host.
/// This is required for ANSI color codes to work in conhost.exe (legacy console).
#[cfg(windows)]
pub fn enable_virtual_terminal_processing() {
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(nStdHandle: u32) -> *mut std::ffi::c_void;
        fn GetConsoleMode(hConsoleHandle: *mut std::ffi::c_void, lpMode: *mut u32) -> i32;
        fn SetConsoleMode(hConsoleHandle: *mut std::ffi::c_void, dwMode: u32) -> i32;
    }

    unsafe {
        let handle = GetStdHandle(STD_OUTPUT_HANDLE);
        if !handle.is_null() {
            let mut mode: u32 = 0;
            if GetConsoleMode(handle, &mut mode) != 0 {
                SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            }
        }
    }
}

#[cfg(not(windows))]
pub fn enable_virtual_terminal_processing() {
    // No-op on non-Windows platforms
}

// ConPTY's compatibility HWND can have WS_VISIBLE too. Its distinct window
// class, not desktop visibility, separates it from the classic console.
#[cfg(any(windows, test))]
fn classic_console_output_profile(class: &str, vt_output: bool, build: Option<u32>) -> bool {
    class == "ConsoleWindowClass" && vt_output
        && build.is_some_and(|build| build >= 15063) // Win10 1703 adds full RGB rendering.
}

#[cfg(windows)]
pub(crate) fn is_classic_console_output() -> bool {
    use windows_sys::Win32::System::Console::{
        GetConsoleCursorInfo, GetConsoleMode, GetConsoleWindow, GetStdHandle,
        CONSOLE_CURSOR_INFO, ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_OUTPUT_HANDLE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW;

    // SAFETY: GetConsoleWindow has no arguments; its returned HWND is borrowed.
    let window = unsafe { GetConsoleWindow() };
    let mut class = [0u16; 64];
    // SAFETY: class is writable for the supplied UTF-16 count. The API rejects
    // invalid HWNDs and bounds a successful length to the supplied buffer.
    let len = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
    if len <= 0 { return false; }
    // SAFETY: STD_OUTPUT_HANDLE is a valid selector; the returned handle is borrowed.
    let handle = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    let mut mode = 0;
    let mut cursor = CONSOLE_CURSOR_INFO::default();
    // GetConsoleMode also accepts input handles, whose 0x4 bit means echo.
    // The cursor query verifies stdout is an output screen buffer instead.
    // SAFETY: cursor is a writable, correctly laid-out output structure. The
    // API validates the handle and does not retain the pointer after returning.
    let vt_output = unsafe { GetConsoleCursorInfo(handle, &mut cursor) } != 0
        // SAFETY: mode is writable for the call; the API validates the handle
        // and does not retain the pointer after returning.
        && unsafe { GetConsoleMode(handle, &mut mode) } != 0
        && mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0;
    classic_console_output_profile(
        &String::from_utf16_lossy(&class[..len as usize]), vt_output,
        crate::ssh_input::windows_build_number(),
    )
}

#[cfg(not(windows))]
pub(crate) fn is_classic_console_output() -> bool { false }

#[cfg(test)]
mod terminal_feature_console_tests {
    use super::classic_console_output_profile;

    #[test]
    fn classic_console_requires_positive_supported_output_evidence() {
        for (class, vt_output, build, expected) in [
            ("ConsoleWindowClass", true, Some(15063), true),
            ("ConsoleWindowClass", true, Some(22631), true),
            ("PseudoConsoleWindow", true, Some(22631), false),
            ("", true, Some(22631), false),
            ("OtherWindowClass", true, Some(22631), false),
            ("ConsoleWindowClass", false, Some(22631), false),
            ("ConsoleWindowClass", true, None, false),
            ("ConsoleWindowClass", true, Some(15062), false),
        ] {
            assert_eq!(classic_console_output_profile(class, vt_output, build), expected,
                "{class} vt_output={vt_output} build={build:?}");
        }
    }
}

#[cfg(windows)]
#[derive(Default)]
pub(crate) struct ControlConsoleReader {
    high_surrogate: Option<u16>,
}

#[cfg(windows)]
impl ControlConsoleReader {
    pub(crate) fn read(&mut self, buf: &mut [u8; 4096]) -> std::io::Result<usize> {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetStdHandle(id: u32) -> *mut std::ffi::c_void;
            fn ReadConsoleW(
                handle: *mut std::ffi::c_void,
                buf: *mut u16,
                len: u32,
                read: *mut u32,
                reserved: *mut std::ffi::c_void,
            ) -> i32;
        }
        self.read_with(buf, |wide| {
            let mut read = 0;
            let ok = unsafe {
                ReadConsoleW(
                    GetStdHandle(-10i32 as u32),
                    wide.as_mut_ptr(),
                    wide.len() as u32,
                    &mut read,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(read as usize)
        })
    }

    fn read_with(
        &mut self,
        buf: &mut [u8; 4096],
        mut read: impl FnMut(&mut [u16]) -> std::io::Result<usize>,
    ) -> std::io::Result<usize> {
        loop {
            // Each UTF-16 unit needs at most three UTF-8 bytes, including replacement characters.
            let mut wide = [0u16; 4096 / 3];
            let offset = if let Some(high) = self.high_surrogate {
                wide[0] = high;
                1
            } else {
                0
            };
            let read = read(&mut wide[offset..])?;
            let mut len = offset + read;
            self.high_surrogate = None;
            if read != 0 && (0xD800..=0xDBFF).contains(&wide[len - 1]) {
                len -= 1;
                self.high_surrogate = Some(wide[len]);
            }
            let text = String::from_utf16_lossy(&wide[..len]);
            if read == 0 || !text.is_empty() {
                let bytes = text.as_bytes();
                buf[..bytes.len()].copy_from_slice(bytes);
                return Ok(bytes.len());
            }
            // A high surrogate alone is incomplete input, not EOF. Read its next batch.
        }
    }
}

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_control_console_reader.rs"]
mod tests_control_console_reader;

/// Issue #473: query the HOST terminal for its colors (OSC 10/11 fg/bg, the
/// OSC 4 16-color palette, and the CSI ?996n light/dark scheme) at client
/// attach time, so the server can answer the same queries when pane
/// applications (GitHub Copilot CLI, vim, ...) issue them.
///
/// Writes the queries plus a DA1 (`CSI c`) sentinel to stdout and drains
/// console input until the DA1 reply arrives (every terminal answers DA1) or
/// a 500ms deadline passes.  Runs BEFORE the client's input pump starts, so
/// the replies cannot be misparsed as keystrokes.  Returns the colors in
/// `HostColors::to_spec` wire form, or None when stdin is not a console or
/// the host reported nothing useful.
///
/// The `PSMUX_HOST_COLORS` environment variable short-circuits the query and
/// is also the escape hatch for hosts that misreport.
pub fn query_host_terminal_colors() -> Option<String> {
    if let Ok(v) = std::env::var("PSMUX_HOST_COLORS") {
        let hc = crate::types::HostColors::from_spec(&v);
        if hc.has_any() || hc.dark.is_some() {
            return Some(hc.to_spec());
        }
    }
    // Never interrogate psmux itself.  When this client runs inside a psmux
    // pane or popup, the "host terminal" is psmux, and psmux answers these
    // queries by injecting the replies as console KEY_EVENT records into the
    // child's input buffer (server::helpers::answer_color_queries ->
    // send_vt_response).  That injection is asynchronous: it happens on a later
    // server tick, routinely after the 500ms drain below has given up, because
    // psmux never answers the DA1 sentinel that would end the drain early.
    // Whatever lands late stays queued in the console input buffer, and the
    // client's normal input pump then reads it as keystrokes and forwards it to
    // the session it is attached to, typing `ESC]10;rgb:...` garbage into that
    // pane.  The parent server plants the real terminal's colors in
    // PSMUX_HOST_COLORS instead (pane::set_host_colors_env), which the
    // short-circuit above picks up, so nesting keeps the right palette without
    // ever putting a query on the wire.
    if crate::util::psmux_drawn_terminal() {
        return None;
    }
    query_host_terminal_colors_impl()
}

#[cfg(not(windows))]
fn query_host_terminal_colors_impl() -> Option<String> { None }

#[cfg(windows)]
fn query_host_terminal_colors_impl() -> Option<String> {
    use std::io::Write as _;

    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
    const ENABLE_LINE_INPUT: u32 = 0x0002;
    const ENABLE_ECHO_INPUT: u32 = 0x0004;
    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;
    const KEY_EVENT: u16 = 0x0001;

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct KeyEventRecord {
        key_down: i32,
        repeat_count: u16,
        virtual_key_code: u16,
        virtual_scan_code: u16,
        u_char: u16,
        control_key_state: u32,
    }
    #[repr(C)]
    #[derive(Copy, Clone)]
    struct InputRecord {
        event_type: u16,
        _padding: u16,
        event: KeyEventRecord,
        // KEY_EVENT_RECORD is the largest union member; no extra space needed.
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(nStdHandle: u32) -> *mut std::ffi::c_void;
        fn GetConsoleMode(hConsoleHandle: *mut std::ffi::c_void, lpMode: *mut u32) -> i32;
        fn SetConsoleMode(hConsoleHandle: *mut std::ffi::c_void, dwMode: u32) -> i32;
        fn GetNumberOfConsoleInputEvents(hConsoleInput: *mut std::ffi::c_void, lpcNumberOfEvents: *mut u32) -> i32;
        // Buffer is untyped at the ABI: each module keeps its own view of
        // INPUT_RECORD, so every extern declaration of this function in the
        // crate uses *mut c_void (clashing_extern_declarations).
        fn ReadConsoleInputW(hConsoleInput: *mut std::ffi::c_void, lpBuffer: *mut std::ffi::c_void, nLength: u32, lpNumberOfEventsRead: *mut u32) -> i32;
    }

    unsafe {
        let h_in = GetStdHandle(STD_INPUT_HANDLE);
        if h_in.is_null() || h_in == (-1isize) as *mut std::ffi::c_void {
            return None;
        }
        let mut orig_mode: u32 = 0;
        if GetConsoleMode(h_in, &mut orig_mode) == 0 {
            return None; // stdin is not a console (e.g. SSH pipe)
        }
        // Raw + VTI: the host's reply bytes must arrive verbatim as KEY_EVENT
        // u_char records; without VTI conhost tries to translate the OSC
        // sequences into key encodings and mangles them.
        let raw_mode = (orig_mode & !(ENABLE_PROCESSED_INPUT | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT))
            | ENABLE_VIRTUAL_TERMINAL_INPUT;
        SetConsoleMode(h_in, raw_mode);

        let mut queries = String::from("\x1b]10;?\x1b\\\x1b]11;?\x1b\\");
        for i in 0..16 {
            queries.push_str(&format!("\x1b]4;{};?\x1b\\", i));
        }
        queries.push_str("\x1b[?996n");
        // What the cursor's blinking is set to right now, so teardown can put
        // it back if `cursor-blink` is going to change it. DEC private mode 12
        // has no "back to the terminal's default", only the two states, so the
        // state it had has to be read rather than assumed. Measured on Windows
        // Terminal: `\x1b[?12$p` is answered with `\x1b[?12;1$y`.
        queries.push_str("\x1b[?12$p");
        // And what the cursor's shape is, for the same reason: the reset that
        // takes a shape back, `ESC [ 0 q`, goes to the TERMINAL's default and
        // not to what the user had. Measured on Windows Terminal:
        // `ESC P $ q SP q ESC \` is answered with `ESC P 1 $ r 0 SP q ESC \`.
        queries.push_str("\x1bP$q q\x1b\\");
        // The cell size in pixels, to draw pane sixel images at
        // (sixel::host::parse_cell_size).
        queries.push_str("\x1b[16t\x1b[14t");
        queries.push_str("\x1b[c"); // DA1 sentinel: always answered, marks the end
        {
            let mut out = std::io::stdout();
            if out.write_all(queries.as_bytes()).is_err() || out.flush().is_err() {
                SetConsoleMode(h_in, orig_mode);
                return None;
            }
        }

        crate::startup_trace::mark("cli.colors.sent");
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        let mut buf: Vec<u8> = Vec::with_capacity(1024);
        let mut records: [InputRecord; 64] = [InputRecord {
            event_type: 0, _padding: 0,
            event: KeyEventRecord { key_down: 0, repeat_count: 0, virtual_key_code: 0, virtual_scan_code: 0, u_char: 0, control_key_state: 0 },
        }; 64];
        // Issue #646: the DA1 sentinel proves the host *answered*, not that it
        // has *finished* answering.  WezTerm replies to DA1 before the sixteen
        // OSC 4 colour reports, so leaving on the sentinel alone left those
        // reports in flight.  conhost then swallowed most of them and passed a
        // torn tail of one (`555\x1b\`) into the console input queue after the
        // drain had already restored the original mode, and the client's input
        // pump read that tail as the keystrokes `5 5 5 Alt+\` and typed them
        // into the pane.  Measured on every WezTerm start: the drain returned
        // in 0ms holding 28 bytes (the DA1 reply alone) with an empty queue,
        // and the fragment landed in that queue 26ms to 40ms later.
        //
        // So once the sentinel is in, keep reading until the console input has
        // stayed quiet for the settle window, and keep what arrives rather than
        // discard it: a reply that was merely late is still a reply, and
        // parsing it can only make the palette more complete.  (Under WezTerm
        // it does not: conhost eats all eighteen replies and hands over only the
        // torn tail, so the palette stays empty there either way.  The bug being
        // fixed is the fragment reaching the pane, not the palette.)
        //
        // A settle window rather than a count of the replies received, because
        // conhost never answers OSC 10/11 (29676f3), so waiting for all eighteen
        // would burn the full deadline on every start there.  The 500ms deadline
        // still bounds everything, so a host that chatters cannot hold startup
        // up.
        //
        // `settle_window` decides how long, and only hosts on the VT input path
        // wait at all.  `ends_mid_sequence` below is unconditional: refusing to
        // hand back a half read reply costs nothing on any path.
        let settle = settle_window(crate::ssh_input::needs_vt_input());
        let mut sentinel = false;
        let mut last_input = std::time::Instant::now();
        while std::time::Instant::now() < deadline {
            let mut avail: u32 = 0;
            if GetNumberOfConsoleInputEvents(h_in, &mut avail) == 0 { break; }
            if avail == 0 {
                // Leave only from a settled queue, and never part way through a
                // sequence: half a reply left behind is the exact tear this
                // guards against.  With a zero settle this is the first idle
                // poll after the sentinel, which is where the old code stopped.
                if sentinel && last_input.elapsed() >= settle && !ends_mid_sequence(&buf) {
                    break;
                }
                let idle = if sentinel { 2 } else { 5 };
                std::thread::sleep(std::time::Duration::from_millis(idle));
                continue;
            }
            let mut read: u32 = 0;
            if ReadConsoleInputW(h_in, records.as_mut_ptr() as *mut _, 64, &mut read) == 0 { break; }
            for rec in records.iter().take(read as usize) {
                if rec.event_type != KEY_EVENT || rec.event.key_down == 0 { continue; }
                let wch = rec.event.u_char;
                if wch == 0 { continue; }
                if wch < 0x80 {
                    buf.push(wch as u8);
                } else if let Some(c) = char::from_u32(wch as u32) {
                    let mut utf8 = [0u8; 4];
                    buf.extend_from_slice(c.encode_utf8(&mut utf8).as_bytes());
                }
            }
            last_input = std::time::Instant::now();
            // The DA1 reply (CSI ? ... c) opens the settle window rather than
            // ending the drain.
            if !sentinel { sentinel = find_csi_terminated(&buf, b'c'); }
        }
        SetConsoleMode(h_in, orig_mode);
        crate::startup_trace::mark_detail("cli.colors.done", &format!("bytes={}", buf.len()));

        crate::rendering::note_host_blink_before(parse_decrqm_blink(&buf));
        crate::rendering::note_host_shape_before(parse_decrqss_cursor_style(&buf));
        crate::sixel::host::note_host_sixel(crate::sixel::host::parse_da1_sixel(&buf));
        let (cols, rows) = crossterm::terminal::size().unwrap_or((0, 0));
        crate::sixel::host::note_host_cell_px(crate::sixel::host::parse_cell_size(&buf, cols, rows));
        let hc = parse_host_color_replies(&buf);
        if hc.has_any() || hc.dark.is_some() {
            Some(hc.to_spec())
        } else {
            None
        }
    }
}

/// What the terminal answered about DEC private mode 12, the cursor's
/// blinking, in a DECRQM reply: `CSI ? 12 ; Ps $ y`.
///
/// `Ps` is 1 set and 3 permanently set, 2 reset and 4 permanently reset, and 0
/// for a mode the terminal does not recognise. Anything else, or no reply at
/// all, is `None`: nobody said, and teardown must not pretend otherwise.
pub(crate) fn parse_decrqm_blink(buf: &[u8]) -> Option<bool> {
    let needle = b"\x1b[?12;";
    let at = buf.windows(needle.len()).position(|w| w == needle)?;
    let rest = &buf[at + needle.len()..];
    let end = rest.iter().position(|&b| b == b'$')?;
    if rest.get(end + 1) != Some(&b'y') {
        return None;
    }
    match std::str::from_utf8(&rest[..end]).ok()?.trim() {
        "1" | "3" => Some(true),
        "2" | "4" => Some(false),
        _ => None,
    }
}

/// What the terminal answered about its cursor shape in a DECRQSS reply:
/// `DCS 1 $ r Ps SP q ST`, where `Ps` is the DECSCUSR code it would report for
/// the cursor it is drawing now, and an empty `Ps` means 0.
///
/// A terminal that will not say answers `DCS 0 $ r ST` instead, which is a
/// refusal and comes back as `None`, the same as no reply at all.
pub(crate) fn parse_decrqss_cursor_style(buf: &[u8]) -> Option<u8> {
    let needle = b"\x1bP1$r";
    let at = buf.windows(needle.len()).position(|w| w == needle)?;
    let rest = &buf[at + needle.len()..];
    let end = rest.windows(2).position(|w| w == b" q")?;
    let digits = std::str::from_utf8(&rest[..end]).ok()?.trim();
    if digits.is_empty() {
        return Some(0);
    }
    digits.parse::<u8>().ok().filter(|code| *code <= 6)
}

/// How long the colour drain keeps reading after the DA1 sentinel lands, for a
/// client whose host terminal is (or is not) on the VT input path (issue #646).
///
/// The window exists because the sentinel proves the host *answered*, not that
/// it has *finished* answering.  Only a host that answers DA1 FIRST leaves
/// replies in flight behind it, and only those hosts should pay for the wait.
/// Measured, 5 starts each: the drain's own duration, and `buf_len`, how much it
/// was holding when it left.
///
/// ```text
///   host              buf_len  no window   always    gated
///   conhost                36       0ms      76ms      0ms
///   Windows Terminal      511       5ms   76-82ms    5-6ms
///   WezTerm                28       0ms  75-117ms  76-113ms
/// ```
///
/// `buf_len` is the whole argument.  Windows Terminal hands over all 511 bytes
/// with an empty queue behind them, ending
/// `...f2/f2f2<ESC>\<ESC>[?61;4;...;52c`: its colour replies arrive FIRST and
/// DA1 last, so nothing is in flight and waiting prevents nothing.  conhost
/// answers DA1 and nothing else, ever.  Only WezTerm leaves holding 28 bytes,
/// the sentinel alone, while sixteen replies are still coming.  So an
/// unconditional window would add ~76ms to every attached start on the two
/// hosts that never had the bug, and startup time is a first class metric here.
///
/// `needs_vt_input()` is exactly the population where DA1 was measured arriving
/// first: WezTerm (via `TERM_PROGRAM` / `WEZTERM_PANE`), JediTerm, SSH.  Should
/// another host turn out to answer DA1 first, widen this on a measurement of
/// that host, not on a hunch.  Alacritty (via `ALACRITTY_LOG`) joined on one:
/// under Alacritty 0.17.0 without the window, the client's input pump read the
/// tail of a reply, `55` and `ESC \`, 8ms after it started, and typed it into
/// the pane.
///
/// 75ms, not the 30ms the report proposed: the DA1 reply lands within 2ms, so a
/// 30ms window closes at ~31ms and still lost the race to the 26ms to 40ms
/// arrivals about half the time (measured 2 of 5, then 3 of 8).  75ms clears the
/// slowest arrival seen in 24 starts by 35ms.
#[cfg(windows)]
pub(crate) fn settle_window(vt_input_path: bool) -> std::time::Duration {
    if vt_input_path {
        std::time::Duration::from_millis(75)
    } else {
        std::time::Duration::ZERO
    }
}

/// Where a run of terminal reply bytes has got to (issue #646).
#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ReplyScan {
    /// Between sequences: safe to stop reading here.
    Ground,
    /// Saw ESC, waiting to learn what kind of sequence it introduces.
    Esc,
    /// ESC followed by intermediate bytes, waiting for the final byte.
    EscIntermediate,
    /// Inside `CSI ...`, waiting for the final byte.
    Csi,
    /// Inside a string sequence (OSC/DCS/SOS/PM/APC), waiting for BEL or ST.
    Str,
    /// Saw ESC inside a string sequence: `\` makes it the ST terminator.
    StrEsc,
}

/// True when `buf` stops part way through an escape sequence, i.e. the host is
/// still mid reply and more bytes belong to what is already buffered.
///
/// Issue #646: the colour drain must never hand the console back to the input
/// pump holding half a reply, because the remaining half would be read as
/// keystrokes and typed into the pane.  Costs nothing in the common case: with
/// nothing in flight the buffer ends at a sequence boundary and the drain
/// leaves exactly when it otherwise would.
#[cfg(windows)]
pub(crate) fn ends_mid_sequence(buf: &[u8]) -> bool {
    let mut state = ReplyScan::Ground;
    for &b in buf {
        state = match state {
            ReplyScan::Ground => if b == 0x1b { ReplyScan::Esc } else { ReplyScan::Ground },
            ReplyScan::Esc => match b {
                b'[' => ReplyScan::Csi,
                // OSC, DCS, SOS, PM and APC all run until a string terminator.
                b']' | b'P' | b'X' | b'^' | b'_' => ReplyScan::Str,
                0x1b => ReplyScan::Esc,
                0x20..=0x2f => ReplyScan::EscIntermediate,
                // Any other byte is the final byte of a two byte escape.
                _ => ReplyScan::Ground,
            },
            ReplyScan::EscIntermediate => match b {
                0x20..=0x2f => ReplyScan::EscIntermediate,
                0x1b => ReplyScan::Esc,
                _ => ReplyScan::Ground,
            },
            ReplyScan::Csi => match b {
                0x40..=0x7e => ReplyScan::Ground, // final byte
                0x1b => ReplyScan::Esc,           // abandoned mid sequence
                _ => ReplyScan::Csi,              // parameter / intermediate
            },
            ReplyScan::Str => match b {
                0x07 => ReplyScan::Ground, // BEL terminator
                0x1b => ReplyScan::StrEsc,
                _ => ReplyScan::Str,
            },
            ReplyScan::StrEsc => match b {
                b'\\' => ReplyScan::Ground, // ESC \ string terminator
                0x07 => ReplyScan::Ground,
                _ => ReplyScan::Str,
            },
        };
    }
    state != ReplyScan::Ground
}

/// True when `buf` contains a complete `CSI ? ... <final>` sequence with the
/// given final byte (used to spot the DA1 `\x1b[?...c` sentinel reply).
#[cfg(windows)]
pub(crate) fn find_csi_terminated(buf: &[u8], final_byte: u8) -> bool {
    let mut i = 0;
    while i + 2 < buf.len() {
        if buf[i] == 0x1b && buf[i + 1] == b'[' && buf[i + 2] == b'?' {
            let mut j = i + 3;
            while j < buf.len() {
                let b = buf[j];
                if b.is_ascii_alphabetic() {
                    if b == final_byte { return true; }
                    break;
                }
                j += 1;
            }
            i = j;
        }
        i += 1;
    }
    false
}

/// Parse the host terminal's replies to the color queries issued by
/// `query_host_terminal_colors`: OSC 10/11/4 color reports (BEL- or
/// ST-terminated) and the CSI ?997;1n / ?997;2n dark/light report.
pub fn parse_host_color_replies(buf: &[u8]) -> crate::types::HostColors {
    let mut hc = crate::types::HostColors::empty();
    let text = String::from_utf8_lossy(buf);
    // OSC replies: \x1b]<num>;[<idx>;]<color> terminated by BEL or ESC \
    let mut rest: &str = &text;
    while let Some(start) = rest.find("\x1b]") {
        let body_start = start + 2;
        let body = &rest[body_start..];
        let end = body.find('\x07')
            .into_iter()
            .chain(body.find("\x1b\\"))
            .min();
        let Some(end) = end else { break };
        let seq = &body[..end];
        if let Some(payload) = seq.strip_prefix("10;") {
            if let Some(rgb) = crate::types::parse_x11_color(payload) { hc.fg = Some(rgb); }
        } else if let Some(payload) = seq.strip_prefix("11;") {
            if let Some(rgb) = crate::types::parse_x11_color(payload) { hc.bg = Some(rgb); }
        } else if let Some(p) = seq.strip_prefix("4;") {
            if let Some((idx, payload)) = p.split_once(';') {
                if let (Ok(i), Some(rgb)) = (idx.parse::<usize>(), crate::types::parse_x11_color(payload)) {
                    if i < 16 { hc.palette[i] = Some(rgb); }
                }
            }
        }
        rest = &body[end..];
    }
    if text.contains("\x1b[?997;1n") { hc.dark = Some(true); }
    else if text.contains("\x1b[?997;2n") { hc.dark = Some(false); }
    hc
}

/// Clear `ENABLE_VIRTUAL_TERMINAL_INPUT` (VTI, 0x0200) from the console stdin.
///
/// crossterm 0.28's `enable_raw_mode()` sets VTI.  When psmux runs inside a
/// ConPTY-based terminal (e.g. WezTerm), VTI tells conhost to pass VT bytes
/// through as raw KEY_EVENT records instead of properly translating them to
/// INPUT_RECORDs with virtual-key codes.  This breaks crossterm's event parser
/// because it expects translated INPUT_RECORDs for regular key events.
///
/// For local (non-SSH) sessions, we do not need VTI — crossterm reads native
/// INPUT_RECORDs via `ReadConsoleInputW`.  The SSH input path has its OWN
/// `SetConsoleMode(+VTI)` call, so this only runs for local mode.
///
/// Windows Terminal is unaffected because it IS the console host (no ConPTY
/// pipe translation).  The fix specifically helps ConPTY-hosted terminals.
#[cfg(windows)]
pub fn disable_vti_on_stdin() {
    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(nStdHandle: u32) -> *mut std::ffi::c_void;
        fn GetConsoleMode(hConsoleHandle: *mut std::ffi::c_void, lpMode: *mut u32) -> i32;
        fn SetConsoleMode(hConsoleHandle: *mut std::ffi::c_void, dwMode: u32) -> i32;
    }

    unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE);
        if handle.is_null() || handle == (-1isize) as *mut std::ffi::c_void {
            return;
        }
        let mut mode: u32 = 0;
        if GetConsoleMode(handle, &mut mode) != 0 {
            let had_vti = mode & ENABLE_VIRTUAL_TERMINAL_INPUT != 0;
            crate::debug_log::input_log("console", &format!(
                "stdin mode before: 0x{:04X} VTI={}", mode, had_vti
            ));
            if had_vti {
                let new_mode = mode & !ENABLE_VIRTUAL_TERMINAL_INPUT;
                SetConsoleMode(handle, new_mode);
                crate::debug_log::input_log("console", &format!(
                    "stdin mode after: 0x{:04X} (VTI cleared)", new_mode
                ));
            }
        }
    }
}

#[cfg(not(windows))]
pub fn disable_vti_on_stdin() {
    // No-op on non-Windows platforms
}

/// One console handle's mode before and after `RawVtConsole::enable`.
#[derive(Debug, Clone, Copy)]
pub struct ConsoleModeChange {
    pub before: u32,
    pub after: u32,
    pub set_ok: bool,
}

/// The console set up for a client that moves VT bytes in both directions
/// itself (control mode, passthrough): stdin without line input, echo and
/// Ctrl+C processing and with VT input, so keys arrive as the bytes a
/// terminal sends; stdout with VT processing and without the carriage return
/// conhost adds to a line feed. A handle that is not a console is left
/// alone. `restore` (also run on drop) puts the modes back.
pub struct RawVtConsole {
    pub stdin: Option<ConsoleModeChange>,
    pub stdout: Option<ConsoleModeChange>,
    restored: std::sync::atomic::AtomicBool,
}

#[cfg(windows)]
mod raw_vt_console {
    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetStdHandle(n: u32) -> *mut std::ffi::c_void;
        pub fn GetConsoleMode(h: *mut std::ffi::c_void, m: *mut u32) -> i32;
        pub fn SetConsoleMode(h: *mut std::ffi::c_void, m: u32) -> i32;
    }
    pub const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    pub const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    pub const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
    pub const ENABLE_LINE_INPUT: u32 = 0x0002;
    pub const ENABLE_ECHO_INPUT: u32 = 0x0004;
    pub const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;
    pub const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
    pub const DISABLE_NEWLINE_AUTO_RETURN: u32 = 0x0008;

    pub fn switch(std_handle: u32, mode: impl Fn(u32) -> u32) -> Option<super::ConsoleModeChange> {
        unsafe {
            let h = GetStdHandle(std_handle);
            let mut before: u32 = 0;
            if GetConsoleMode(h, &mut before) == 0 {
                return None;
            }
            let after = mode(before);
            let set_ok = SetConsoleMode(h, after) != 0;
            Some(super::ConsoleModeChange { before, after, set_ok })
        }
    }

    pub fn put_back(std_handle: u32, change: &Option<super::ConsoleModeChange>) {
        if let Some(c) = change {
            unsafe {
                SetConsoleMode(GetStdHandle(std_handle), c.before);
            }
        }
    }
}

impl RawVtConsole {
    #[cfg(windows)]
    pub fn enable() -> Self {
        use raw_vt_console::*;
        let stdin = switch(STD_INPUT_HANDLE, |m| {
            (m & !(ENABLE_PROCESSED_INPUT | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT))
                | ENABLE_VIRTUAL_TERMINAL_INPUT
        });
        let stdout = switch(STD_OUTPUT_HANDLE, |m| {
            m | ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN
        });
        RawVtConsole { stdin, stdout, restored: std::sync::atomic::AtomicBool::new(false) }
    }

    #[cfg(not(windows))]
    pub fn enable() -> Self {
        RawVtConsole { stdin: None, stdout: None, restored: std::sync::atomic::AtomicBool::new(false) }
    }

    /// Put the console modes back. Only the first call does anything.
    pub fn restore(&self) {
        if self.restored.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        #[cfg(windows)]
        {
            use raw_vt_console::*;
            put_back(STD_INPUT_HANDLE, &self.stdin);
            put_back(STD_OUTPUT_HANDLE, &self.stdout);
        }
    }
}

impl Drop for RawVtConsole {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Drop an "ignore Ctrl+C" state inherited from whatever launched psmux
/// (issue #668).
///
/// `RTL_USER_PROCESS_PARAMETERS.ConsoleFlags` bit 0 is the process's "Ctrl+C is
/// disabled" state.  `SetConsoleCtrlHandler(NULL, TRUE)` sets it, so does
/// `CreateProcess` with `CREATE_NEW_PROCESS_GROUP`, and (this is the part that
/// makes it a psmux problem) it is INHERITED by every child, including across
/// `CREATE_NEW_CONSOLE` (measured: a child created with
/// `CREATE_NEW_CONSOLE | CREATE_NEW_PROCESS_GROUP` from a clean parent reads
/// clear, and the same child from a parent holding the bit reads set).  Windows
/// offers no API to read it back.
///
/// So when anything above psmux holds that bit (a launcher that backgrounds a
/// shell with `CREATE_NEW_PROCESS_GROUP` (Node's `spawn({detached:true})` does
/// exactly this), a build/CI harness, a wrapper that called
/// `SetConsoleCtrlHandler(NULL, TRUE)` and did not restore it), the psmux CLI
/// inherits it, `spawn_server_hidden` hands it to the server, and the server
/// hands it to every ConPTY pane shell and thereby to every program the user
/// runs in a pane.  `GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0)` then still
/// returns success, the pane child is still on the console it was broadcast to,
/// and conhost still skips it: `send-keys C-c` becomes a silent no-op for the
/// whole session, for its whole life, with nothing anywhere to say so.
///
/// tmux has the same hazard on Unix and answers it the same way: pane children
/// get default signal dispositions (`proc_clear_signals`), so a tmux started
/// with SIGINT ignored still gives its panes a working interrupt.  A pane's
/// interrupt belongs to the pane, not to whatever shell happened to start the
/// server, so the bit is cleared once at server startup, before any pane, warm
/// spare or child server is spawned, so all of them are born able to hear it.
///
/// The server's own protection against the events it meets on pane consoles is
/// a handler, `mouse_inject::survive_ctrl_c_while_attached`.  A console change
/// empties the handler list, so `free_and_attach` and `detach_console` hold this
/// bit across each change, only until the handler is back, and clear it again,
/// and `send_ctrl_c_event` raises it around each broadcast.
#[cfg(windows)]
pub fn clear_inherited_ctrl_c_ignore() {
    type HandlerRoutine = unsafe extern "system" fn(u32) -> i32;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<HandlerRoutine>, add: i32) -> i32;
    }

    // Passing a NULL routine with add=0 clears ConsoleFlags bit 0.  It is a
    // plain write to this process's parameter block: it works with no console
    // attached (measured: ok=1 with the process detached), and it does not
    // touch any real handler this process has installed.
    unsafe {
        SetConsoleCtrlHandler(None, 0);
    }
}

#[cfg(not(windows))]
pub fn clear_inherited_ctrl_c_ignore() {
    // No-op on non-Windows platforms: tmux's own proc_clear_signals covers it.
}

/// Install a console control handler on Windows to prevent termination on client detach.
#[cfg(windows)]
pub fn install_console_ctrl_handler() {
    type HandlerRoutine = unsafe extern "system" fn(u32) -> i32;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<HandlerRoutine>, add: i32) -> i32;
    }

    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;
    const CTRL_CLOSE_EVENT: u32 = 2;
    const CTRL_LOGOFF_EVENT: u32 = 5;
    const CTRL_SHUTDOWN_EVENT: u32 = 6;

    unsafe extern "system" fn handler(ctrl_type: u32) -> i32 {
        match ctrl_type {
            // Never let a Ctrl+C / Ctrl+Break signal terminate the server — that
            // would tear down every session at once.  When psmux relays such a
            // signal to a pane's child it briefly AttachConsole()s to the child's
            // console, which places the server in that console's process group;
            // a GenerateConsoleCtrlEvent(_, 0) broadcast would then kill the
            // server itself.  SetConsoleCtrlHandler(None,1) only suppresses
            // Ctrl+C, so Ctrl+Break needs this explicit survival (issue #454).
            CTRL_C_EVENT | CTRL_BREAK_EVENT
            | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => 1,
            _ => 0,
        }
    }

    unsafe {
        SetConsoleCtrlHandler(Some(handler), 1);
    }
}

#[cfg(not(windows))]
pub fn install_console_ctrl_handler() {
    // No-op on non-Windows platforms
}

/// Set true by the client's console-control handler when a Ctrl+Break signal
/// is trapped, drained by the client's main loop.  (issue #454)
#[cfg(windows)]
static CLIENT_CTRL_BREAK_PENDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Install a console control handler on the ATTACHED CLIENT so Ctrl+Break
/// interrupts the pane's foreground program instead of killing the client and
/// detaching the still-running session (issue #454).
///
/// Ctrl+Break is ALWAYS delivered as a CTRL_BREAK_EVENT console signal — it
/// cannot be read as a keystroke even in raw mode — so crossterm's key loop
/// never sees it.  With no handler installed the OS default terminates the
/// client, which is exactly the reported bug: the session survives on the
/// server while the attached window vanishes.  We trap the signal, return TRUE
/// to stay alive, and flag the main loop to forward a `send-key C-Break` to the
/// server, which interrupts the pane's foreground program via the reliable
/// Ctrl+C path (a real CTRL_BREAK_EVENT cannot be relayed into a ConPTY child).
/// A stray CTRL_C signal (rare in raw mode, where Ctrl+C arrives as a keystroke)
/// is likewise swallowed so it can never kill the client.
#[cfg(windows)]
pub fn install_client_console_ctrl_handler() {
    use std::sync::atomic::Ordering;
    type HandlerRoutine = unsafe extern "system" fn(u32) -> i32;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<HandlerRoutine>, add: i32) -> i32;
    }

    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;

    unsafe extern "system" fn handler(ctrl_type: u32) -> i32 {
        match ctrl_type {
            CTRL_BREAK_EVENT => {
                CLIENT_CTRL_BREAK_PENDING.store(true, Ordering::SeqCst);
                // An idle client waits for console input or a frame, up to a
                // second, and a console signal is neither: end the wait so
                // the flag is relayed now rather than at the next deadline.
                crate::ssh_input::frame_wake::signal();
                1
            }
            // Never let a stray Ctrl+C signal terminate the client; normal
            // Ctrl+C is already handled via the keystroke path.
            CTRL_C_EVENT => 1,
            // Close / logoff / shutdown: let the OS proceed with cleanup.
            _ => 0,
        }
    }

    unsafe {
        SetConsoleCtrlHandler(Some(handler), 1);
    }
}

/// Returns true exactly once per trapped Ctrl+Break signal.  (issue #454)
#[cfg(windows)]
pub fn take_client_ctrl_break() -> bool {
    CLIENT_CTRL_BREAK_PENDING.swap(false, std::sync::atomic::Ordering::SeqCst)
}

#[cfg(not(windows))]
pub fn install_client_console_ctrl_handler() {
    // No-op on non-Windows platforms
}

#[cfg(not(windows))]
pub fn take_client_ctrl_break() -> bool {
    false
}

// ---------------------------------------------------------------------------
// Windows Console API mouse injection
// ---------------------------------------------------------------------------
// ConPTY does NOT translate VT mouse escape sequences (e.g. SGR \x1b[<0;10;5M)
// into MOUSE_EVENT INPUT_RECORDs. Writing them to the PTY master appears as
// garbage text in the child app.
//
// The solution: use WriteConsoleInput to inject native MOUSE_EVENT records
// directly into the child's console input buffer.
//
// Flow, per injection, under portable_pty::console_state_lock():
//   FreeConsole() → AttachConsole(child_pid) → CreateFileW("CONIN$")
//   → WriteConsoleInputW(handle, records) → CloseHandle → FreeConsole()
// The CONIN$ handle does NOT outlive the attach: once this process has
// detached, WriteConsoleInputW on it fails with ERROR_INVALID_HANDLE
// (measured on 26200 while moving the paste injection off the server
// thread), so every write happens while attached, inside the lock.
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub mod mouse_inject {
    use std::ffi::c_void;

    const GENERIC_READ: u32  = 0x80000000;
    const GENERIC_WRITE: u32 = 0x40000000;
    const FILE_SHARE_READ: u32  = 0x00000001;
    const FILE_SHARE_WRITE: u32 = 0x00000002;
    const OPEN_EXISTING: u32 = 3;
    const INVALID_HANDLE: isize = -1;

    const MOUSE_EVENT: u16 = 0x0002;
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFFFFFF;

    /// Set once on entry to `server::run_server`.  The server must not re-attach to
    /// its parent's console after an injection: for a cold server the parent
    /// is the client that spawned it, and over ssh that console is the ssh
    /// channel's, so when the client disconnects the server is torn down with
    /// it.  `spawn_server_hidden` gives the server a hidden console of its
    /// own, so `had_console` is true and "server mode: leave detached" did not
    /// hold.
    pub static SERVER_PROCESS: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// Re-attach to the parent's console after an injection, except in the
    /// server, which stays detached.
    unsafe fn reattach_parent_console() {
        if !SERVER_PROCESS.load(std::sync::atomic::Ordering::Relaxed) {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    // dwButtonState flags
    pub const FROM_LEFT_1ST_BUTTON_PRESSED: u32 = 0x0001;
    pub const RIGHTMOST_BUTTON_PRESSED: u32     = 0x0002;
    pub const FROM_LEFT_2ND_BUTTON_PRESSED: u32 = 0x0004; // middle button

    // dwEventFlags
    pub const MOUSE_MOVED: u32       = 0x0001;
    pub const MOUSE_WHEELED: u32     = 0x0004;
    /// Horizontal wheel (tilt wheel, trackpad sideways swipe): a positive
    /// high word is right, a negative one left.
    pub const MOUSE_HWHEELED: u32    = 0x0008;

    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static LAST_DRAG_INJECT: Mutex<Option<Instant>> = Mutex::new(None);
    const DRAG_THROTTLE: Duration = Duration::from_millis(16); // ~60fps

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct COORD {
        x: i16,
        y: i16,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct MOUSE_EVENT_RECORD {
        mouse_position: COORD,
        button_state: u32,
        control_key_state: u32,
        event_flags: u32,
    }

    #[repr(C)]
    struct INPUT_RECORD {
        event_type: u16,
        _padding: u16,
        event: MOUSE_EVENT_RECORD,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn FreeConsole() -> i32;
        fn AttachConsole(process_id: u32) -> i32;
        fn GetConsoleWindow() -> isize;
        fn CreateFileW(
            file_name: *const u16,
            desired_access: u32,
            share_mode: u32,
            security_attributes: *const c_void,
            creation_disposition: u32,
            flags_and_attributes: u32,
            template_file: *const c_void,
        ) -> isize;
        fn WriteConsoleInputW(
            console_input: isize,
            buffer: *const INPUT_RECORD,
            length: u32,
            events_written: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: isize) -> i32;
        fn GetProcessId(process: isize) -> u32;
        fn GetLastError() -> u32;
        fn GetConsoleProcessList(process_list: *mut u32, count: u32) -> u32;
        fn GetCurrentProcessId() -> u32;
        fn SetConsoleCtrlHandler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
        fn SetStdHandle(std_handle: u32, handle: *mut c_void) -> i32;
    }

    /// Issue #1000.  The server stays detached after an injection, but its std
    /// handles still name the console it just left (its own hidden console from
    /// `spawn_server_hidden`, or the pane's).  A write to such a handle fails
    /// with err 87 or 5, and `eprintln!` panics on any failure except an
    /// invalid handle, so the next error line the server printed (a refused
    /// `split-window -P`) took the server and every pane down.  Null them, which
    /// is the state a server started with `-d` has from birth: Rust drops a
    /// write to a null std handle as a success, and a ConPTY spawn inherits no
    /// freed console handle (#450).
    unsafe fn forget_console_std_handles() {
        const STD_INPUT_HANDLE: u32 = -10i32 as u32;
        const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
        const STD_ERROR_HANDLE: u32 = -12i32 as u32;
        for h in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            SetStdHandle(h, std::ptr::null_mut());
        }
    }

    /// Console input mode flags
    const ENABLE_MOUSE_INPUT: u32         = 0x0010;
    const ENABLE_EXTENDED_FLAGS: u32      = 0x0080;
    const ENABLE_QUICK_EDIT_MODE: u32     = 0x0040;
    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;

    /// True when `PSMUX_MOUSE_DEBUG=1` asked for the injection log.  Read once.
    pub(crate) fn debug_enabled() -> bool {
        use std::sync::atomic::{AtomicBool, Ordering};
        static CHECKED: AtomicBool = AtomicBool::new(false);
        static ENABLED: AtomicBool = AtomicBool::new(false);

        if !CHECKED.swap(true, Ordering::Relaxed) {
            let on = std::env::var("PSMUX_MOUSE_DEBUG").map_or(false, |v| v == "1" || v == "true");
            ENABLED.store(on, Ordering::Relaxed);
        }
        ENABLED.load(Ordering::Relaxed)
    }

    #[inline]
    fn debug_log(msg: &str) {
        // Write to mouse_debug.log when PSMUX_MOUSE_DEBUG=1 is set.
        if !debug_enabled() { return; }

        let path = format!("{}/mouse_debug.log", crate::paths::psmux_dir());
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            use std::io::Write;
            let _ = writeln!(f, "[platform] {}", msg);
        }
    }

    /// A process id no process will ever have, used by the fault seam below.
    /// Windows hands out ids in multiples of four well below this.
    const NONEXISTENT_PID: u32 = u32::MAX - 3;

    /// Diagnostic seam (issue #597): `PSMUX_FAKE_INJECT_FAIL=1` points every
    /// console attach in this module at a process id that does not exist, so
    /// the attach fails for real, on a host where injection otherwise works.
    ///
    /// Aiming it at a bogus id rather than returning early on purpose: the
    /// detach still happens, the failure report is still assembled, and the
    /// callers still take their real failure branch, so this exercises the
    /// whole path a reporter is living with instead of a shortcut past it.
    /// Read once.
    fn fake_inject_fail() -> bool {
        use std::sync::atomic::{AtomicBool, Ordering};
        static CHECKED: AtomicBool = AtomicBool::new(false);
        static ON: AtomicBool = AtomicBool::new(false);
        if !CHECKED.swap(true, Ordering::Relaxed) {
            let on = std::env::var("PSMUX_FAKE_INJECT_FAIL")
                .map_or(false, |v| v == "1" || v == "true");
            ON.store(on, Ordering::Relaxed);
        }
        ON.load(Ordering::Relaxed)
    }

    /// What this process is attached to right now: the console window handle
    /// (zero for a pseudoconsole, which has no window, and for no console at
    /// all) and the pids sharing that console.
    ///
    /// `GetConsoleProcessList` returns 0 with a last error set when the caller
    /// holds no console, and a count LARGER than the buffer when the console
    /// has more clients than fit, in which case nothing is written.  Both are
    /// reported rather than smoothed over, because "detached" and "attached to
    /// a crowded console" are the two answers this is here to tell apart.
    unsafe fn console_attachment() -> String {
        let win = GetConsoleWindow();
        let mut pids = [0u32; 16];
        let n = GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32);
        let err = GetLastError();
        if n == 0 {
            return format!("window=0x{:X} clients=NONE(err={})", win, err);
        }
        if n as usize > pids.len() {
            return format!("window=0x{:X} clients={}(too many to list)", win, n);
        }
        let list: Vec<String> = pids[..n as usize].iter().map(|p| p.to_string()).collect();
        format!("window=0x{:X} clients=[{}]", win, list.join(","))
    }

    /// Elevation and integrity level of a process, as a short field for the
    /// failure report.  An integrity mismatch between the server and the pane
    /// child is one of the states that makes `AttachConsole` refuse.
    fn token_level(pid: u32) -> String {
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const TOKEN_QUERY: u32 = 0x0008;
        const TOKEN_ELEVATION: u32 = 20;
        const TOKEN_INTEGRITY_LEVEL: u32 = 25;
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        }
        #[link(name = "advapi32")]
        extern "system" {
            fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
            fn GetTokenInformation(
                token: isize,
                class: u32,
                info: *mut c_void,
                len: u32,
                ret_len: *mut u32,
            ) -> i32;
            fn GetSidSubAuthorityCount(sid: *mut c_void) -> *mut u8;
            fn GetSidSubAuthority(sid: *mut c_void, index: u32) -> *mut u32;
        }
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h == 0 { return format!("token=UNREADABLE(err={})", GetLastError()); }
            let mut tok: isize = 0;
            if OpenProcessToken(h, TOKEN_QUERY, &mut tok) == 0 {
                let e = GetLastError();
                CloseHandle(h);
                return format!("token=DENIED(err={})", e);
            }
            let mut elevated: u32 = 0;
            let mut got: u32 = 0;
            let _ = GetTokenInformation(
                tok, TOKEN_ELEVATION,
                &mut elevated as *mut u32 as *mut c_void, 4, &mut got,
            );
            // TOKEN_MANDATORY_LABEL is a SID_AND_ATTRIBUTES whose first field is
            // a SID pointer; the last sub authority is the integrity RID
            // (0x1000 low, 0x2000 medium, 0x3000 high, 0x4000 system).
            let mut buf = [0u8; 64];
            let mut rid: u32 = 0;
            if GetTokenInformation(
                tok, TOKEN_INTEGRITY_LEVEL,
                buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut got,
            ) != 0 {
                let sid = *(buf.as_ptr() as *const *mut c_void);
                if !sid.is_null() {
                    let count = *GetSidSubAuthorityCount(sid);
                    if count > 0 {
                        rid = *GetSidSubAuthority(sid, (count - 1) as u32);
                    }
                }
            }
            CloseHandle(tok);
            CloseHandle(h);
            format!("elevated={} integrity=0x{:X}", elevated != 0, rid)
        }
    }

    /// Spell out what this `AttachConsole` error code means, because the number
    /// on its own is what a bug report carries and the meanings point at very
    /// different causes.
    fn attach_error_meaning(err: u32) -> &'static str {
        match err {
            1 => "ERROR_INVALID_FUNCTION: seen right after this process attached to and left the same console, and a retry a millisecond later takes",
            5 => "ERROR_ACCESS_DENIED: the caller is still attached to a console, or the target console refuses this caller (integrity or session mismatch)",
            6 => "ERROR_INVALID_HANDLE: that process exists but has no console",
            87 => "ERROR_INVALID_PARAMETER: no process with that id",
            _ => "see the Windows system error list",
        }
    }

    /// Parent pid of `pid`, from a Toolhelp snapshot.  Only walked when a
    /// failure report is actually being written.
    fn parent_of(pid: u32) -> Option<u32> {
        #[repr(C)]
        struct PROCESSENTRY32W {
            dw_size: u32,
            cnt_usage: u32,
            th32_process_id: u32,
            th32_default_heap_id: usize,
            th32_module_id: u32,
            cnt_threads: u32,
            th32_parent_process_id: u32,
            pc_pri_class_base: i32,
            dw_flags: u32,
            sz_exe_file: [u16; 260],
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
            fn Process32FirstW(snap: isize, entry: *mut PROCESSENTRY32W) -> i32;
            fn Process32NextW(snap: isize, entry: *mut PROCESSENTRY32W) -> i32;
        }
        const TH32CS_SNAPPROCESS: u32 = 0x00000002;
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE || snap == 0 { return None; }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dw_size = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut found = None;
            if Process32FirstW(snap, &mut e) != 0 {
                loop {
                    if e.th32_process_id == pid {
                        found = Some(e.th32_parent_process_id);
                        break;
                    }
                    if Process32NextW(snap, &mut e) == 0 { break; }
                }
            }
            CloseHandle(snap);
            found
        }
    }

    /// Everything that can explain a refused attach, on one line.
    ///
    /// Built only when the attach has already failed and `PSMUX_MOUSE_DEBUG=1`
    /// is on, so the process walks and token reads here never touch a hot path.
    unsafe fn attach_failure_report(
        site: &str,
        child_pid: u32,
        before: &str,
        freed: i32,
        free_err: u32,
        err1: u32,
        retry: Option<(i32, u32, u32)>,
    ) -> String {
        let me = GetCurrentProcessId();
        let after = console_attachment();
        let alive = crate::platform::process_is_alive(child_pid);
        let name = crate::platform::process_info::get_process_name_or_snapshot(child_pid)
            .unwrap_or_else(|| "?".to_string());
        let parent = parent_of(child_pid)
            .map(|p| format!("{} ({})", p,
                crate::platform::process_info::get_process_name_or_snapshot(p)
                    .unwrap_or_else(|| "?".to_string())))
            .unwrap_or_else(|| "?".to_string());
        let retry_text = match retry {
            Some((f2, fe2, e2)) => format!(
                " retry: FreeConsole ok={} err={} AttachConsole err={} ({})",
                f2 != 0, fe2, e2, attach_error_meaning(e2)
            ),
            None => String::new(),
        };
        format!(
            "{site}: AttachConsole({child_pid}) FAILED err={err1} | {meaning} \
             | server pid={me} {server_token} \
             | console before FreeConsole: {before} \
             | FreeConsole ok={freed_ok} err={free_err} \
             | console after: {after} \
             | target alive={alive} image={name} parent={parent} {target_token} \
             | os build={build}{retry_text}",
            meaning = attach_error_meaning(err1),
            server_token = token_level(me),
            freed_ok = freed != 0,
            target_token = token_level(child_pid),
            build = crate::ssh_input::windows_build_number()
                .map(|b| b.to_string())
                .unwrap_or_else(|| "unknown".to_string()),
        )
    }

    /// Detach this process from whatever console it holds, then attach to the
    /// one `child_pid` is on.  Returns true when the attach took.
    ///
    /// Every injection below opens with this pair.  It used to be written out
    /// at each site with `FreeConsole`'s result thrown away, which is why issue
    /// #597 could not be taken further from a report: a reporter on 19045 saw
    /// `AttachConsole FAILED err=5` on the first attempt of a server's life and
    /// never a success, and `err=5` means either "the caller still holds a
    /// console" or "this console refuses this caller", two very different
    /// causes that the log could not tell apart.
    ///
    /// So the detach is now checked, a denied attach is retried once behind a
    /// second detach (the only thing that can turn "still attached" into a
    /// success), and a final failure writes one line naming every state that
    /// produces this error.  The report is assembled only when the attach has
    /// already failed and the debug log is on.
    unsafe fn free_and_attach(child_pid: u32, site: &str) -> bool {
        // Issue #989: while attached, this process is one of the processes the
        // pane console signals, and a Ctrl+C typed into a cooked pane (a native
        // program on it keeps ENABLE_PROCESSED_INPUT on, which Git Bash always
        // has: its bin\bash.exe launcher is one) becomes a CTRL_C_EVENT that
        // conhost dispatches on its own schedule.  When it lands while we are
        // attached, the server ran its default handler and exited with
        // 0xC000013A, taking every session with it.  The startup handler from
        // `install_console_ctrl_handler` does not help: FreeConsole and
        // AttachConsole each empty the handler list (measured: afterwards, even
        // after an AttachConsole that failed, SetConsoleCtrlHandler(h, FALSE)
        // no longer finds h), so only a handler registered after the change is
        // called.  So: hold the "ignore Ctrl+C" bit across the attach itself
        // (it does survive AttachConsole, measured), register the survival
        // handler, then drop the bit again.  `detach_console` does the same
        // for the way out.  The bit is inherited by child processes, so it is
        // held only for this one call.  ConPTY spawns are excluded by the
        // console lock every caller holds; other spawns (run-shell, hooks) are
        // not, and one that lands in this short window starts with Ctrl+C
        // ignored (measured: 3 in 1,000 under constant Ctrl+C).  The server's
        // bit is known to be clear here (`clear_inherited_ctrl_c_ignore` ran
        // at startup), which is what restoring it to clear relies on.
        let server = SERVER_PROCESS.load(std::sync::atomic::Ordering::Relaxed);
        if server {
            SetConsoleCtrlHandler(None, 1);
        }
        let attached = free_and_attach_unguarded(child_pid, site);
        // In the server, even when the attach failed: that empties the list
        // too.  Remove first so the list never holds more than one copy, in
        // case a later Windows keeps handlers across AttachConsole.
        if attached || server {
            SetConsoleCtrlHandler(Some(survive_ctrl_c_while_attached), 0);
            SetConsoleCtrlHandler(Some(survive_ctrl_c_while_attached), 1);
        }
        if server {
            SetConsoleCtrlHandler(None, 0);
            // A failed attach leaves the server detached with nothing to undo.
            if !attached { forget_console_std_handles(); }
        }
        attached
    }

    /// Leave the pane's console (issue #989).  FreeConsole empties the handler
    /// list, and dispatch is asynchronous, so a CTRL_C_EVENT sent while the
    /// server was attached can reach it at or just after the detach.  With
    /// neither handler nor bit that ends it with 0xC000013A: measured with the
    /// stock Git Bash prompt and repeated Ctrl+C, 5 of 30 runs of 300 presses
    /// died before this, 0 of 30 after.  As in `free_and_attach`: hold the bit
    /// across the change and restore the handler before dropping it.
    unsafe fn detach_console() {
        if !SERVER_PROCESS.load(std::sync::atomic::Ordering::Relaxed) {
            FreeConsole();
            return;
        }
        SetConsoleCtrlHandler(None, 1);
        FreeConsole();
        SetConsoleCtrlHandler(Some(survive_ctrl_c_while_attached), 0);
        SetConsoleCtrlHandler(Some(survive_ctrl_c_while_attached), 1);
        SetConsoleCtrlHandler(None, 0);
        forget_console_std_handles();
    }

    /// The handler `free_and_attach` registers on every attach, and
    /// `detach_console` on every detach in the server (issue #989).  Ctrl+C and
    /// Ctrl+Break on a pane console belong to the pane's programs, never to the
    /// psmux process that is briefly attached to it.  Close, logoff and
    /// shutdown keep their default handling.
    pub(crate) unsafe extern "system" fn survive_ctrl_c_while_attached(ctrl_type: u32) -> i32 {
        if ctrl_type == 0 {
            // Issue #1156: `CtrlCPress::byte_written` watches this to learn
            // that conhost raised the CTRL_C_EVENT from the 0x03 it wrote.
            CTRL_C_SEEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        match ctrl_type {
            0 | 1 => 1, // CTRL_C_EVENT | CTRL_BREAK_EVENT: handled, keep running
            _ => 0,
        }
    }

    #[cfg(test)]
    #[path = "../../../tests-rs/test_issue989_attach_ctrl_c.rs"]
    mod tests_issue989_attach_ctrl_c;

    #[cfg(test)]
    #[path = "../../../tests-rs/test_attach_console_retry.rs"]
    mod tests_attach_console_retry;

    unsafe fn free_and_attach_unguarded(child_pid: u32, site: &str) -> bool {
        let target = if fake_inject_fail() {
            debug_log(&format!(
                "{}: PSMUX_FAKE_INJECT_FAIL=1, aiming at {} instead of {}",
                site, NONEXISTENT_PID, child_pid
            ));
            NONEXISTENT_PID
        } else {
            child_pid
        };
        let before = if debug_enabled() { console_attachment() } else { String::new() };
        let freed = FreeConsole();
        let free_err = GetLastError();

        if AttachConsole(target) != 0 { return true; }
        let child_pid = target;
        let err1 = GetLastError();

        let delays = attach_retry_delays_ms(err1);
        if !delays.is_empty() {
            let mut last = err1;
            for (n, ms) in delays.iter().enumerate() {
                std::thread::sleep(std::time::Duration::from_millis(*ms));
                let freed_again = FreeConsole();
                if AttachConsole(child_pid) != 0 {
                    debug_log(&format!(
                        "{}: AttachConsole({}) failed err={}, then succeeded on retry {} after {} ms \
                         (FreeConsole ok={})",
                        site, child_pid, err1, n + 1, ms, freed_again != 0
                    ));
                    return true;
                }
                last = GetLastError();
            }
            if debug_enabled() {
                debug_log(&format!(
                    "{} | {} retries failed, the last with err={} ({})",
                    attach_failure_report(site, child_pid, &before, freed, free_err, err1, None),
                    delays.len(), last, attach_error_meaning(last)
                ));
            }
            return false;
        }

        if err1 == 5 {
            // Still attached is the documented meaning, and a second detach is
            // one syscall.  If that rescues it, the log says so, because a
            // reporter needs to know the difference between a race this heals
            // and a console that will never accept us.
            let freed2 = FreeConsole();
            let free_err2 = GetLastError();
            if AttachConsole(child_pid) != 0 {
                debug_log(&format!(
                    "{}: AttachConsole({}) was denied, then succeeded after a second FreeConsole \
                     (first ok={} err={}, second ok={} err={})",
                    site, child_pid, freed != 0, free_err, freed2 != 0, free_err2
                ));
                return true;
            }
            let err2 = GetLastError();
            if debug_enabled() {
                debug_log(&attach_failure_report(
                    site, child_pid, &before, freed, free_err, err1,
                    Some((freed2, free_err2, err2)),
                ));
            }
            return false;
        }

        if debug_enabled() {
            debug_log(&attach_failure_report(
                site, child_pid, &before, freed, free_err, err1, None,
            ));
        }
        false
    }

    /// How long to wait before each further attach after `AttachConsole`
    /// failed with `err`.  Only ERROR_INVALID_FUNCTION (1) is retried here:
    /// it came back now and then for an attach right after this process had
    /// attached to and left the same console (the 2 s console mode re-check
    /// runs just before a wheel record goes in), and the record was dropped.
    /// Measured under the test runner, 10 of 10 took on the first retry, 1 ms
    /// later.  Error 5 has its own immediate retry, and 6 and 87 (no console,
    /// no process) cannot change by waiting.
    pub(crate) fn attach_retry_delays_ms(err: u32) -> &'static [u64] {
        match err {
            1 => &[1, 2, 4],
            _ => &[],
        }
    }

    /// Extract the process ID from a portable_pty::Child trait object.
    ///
    /// Uses the `Child::process_id()` trait method provided by portable-pty 0.9+.
    pub fn get_child_pid(child: &dyn portable_pty::Child) -> Option<u32> {
        child.process_id()
    }

    /// Query whether the child process's console input has
    /// ENABLE_VIRTUAL_TERMINAL_INPUT (0x0200) set.
    ///
    /// When this flag is ON, the process uses VT-based input processing
    /// (crossterm, ratatui apps).  VT mouse sequences written to the ConPTY
    /// input pipe are passed through as KEY_EVENT records, and the app's VT
    /// parser handles them.  If the flag is OFF (e.g. Node.js libuv raw mode
    /// which sets only ENABLE_WINDOW_INPUT), VT mouse sequences should NOT
    /// be written because the app cannot parse them and they appear as garbage.
    pub fn query_vti_enabled(child_pid: u32) -> Option<bool> {
        // Hold across the FreeConsole/AttachConsole dance so a concurrent
        // ConPTY spawn can't stamp freed std handles into a newborn shell
        // (issue #450).  Same guard in every dance function below.
        let _console_guard = portable_pty::console_state_lock();
        unsafe {
            let had_console = GetConsoleWindow() != 0;
            if !free_and_attach(child_pid, "query_vti_enabled") {
                if had_console { reattach_parent_console(); }
                return None;
            }

            let conin: [u16; 7] = [
                'C' as u16, 'O' as u16, 'N' as u16,
                'I' as u16, 'N' as u16, '$' as u16, 0,
            ];
            let handle = CreateFileW(
                conin.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null(),
            );

            if handle == INVALID_HANDLE || handle == 0 {
                debug_log("query_vti_enabled: CreateFileW(CONIN$) FAILED");
                detach_console();
                if had_console { reattach_parent_console(); }
                return None;
            }

            #[link(name = "kernel32")]
            extern "system" {
                fn GetConsoleMode(hConsoleHandle: *mut c_void, lpMode: *mut u32) -> i32;
            }
            let mut mode: u32 = 0;
            let ok = GetConsoleMode(handle as *mut c_void, &mut mode);

            CloseHandle(handle);
            detach_console();
            if had_console { reattach_parent_console(); }

            if ok == 0 {
                debug_log("query_vti_enabled: GetConsoleMode FAILED");
                return None;
            }

            let vti = (mode & ENABLE_VIRTUAL_TERMINAL_INPUT) != 0;
            debug_log(&format!("query_vti_enabled: pid={} mode=0x{:04X} VTI={}", child_pid, mode, vti));
            Some(vti)
        }
    }

    /// Ensure the child process's console input has ENABLE_VIRTUAL_TERMINAL_INPUT
    /// (0x0200) set.
    ///
    /// Root cause of issue #277/#245 scroll-forwarding failure: SGR mouse
    /// escape sequences written to the ConPTY master pipe (`write_mouse_to_pty`
    /// in window_ops.rs) are silently swallowed by conhost's input engine and
    /// NEVER reach the child at all — not even as literal characters — unless
    /// the child's console already has VTI enabled.  Freshly spawned console
    /// apps (a plain shell, or a TUI app that hasn't gotten around to calling
    /// `SetConsoleMode` yet) default to VTI off, so every SGR wheel sequence
    /// psmux writes is dropped before the child ever sees it.
    ///
    /// `send_vt_sequence` (used for the WSL/SSH vt-bridge case, below) already
    /// force-enables VTI before writing for exactly this reason; this function
    /// does the same for the native-ConPTY path so `write_mouse_to_pty` callers
    /// can call it once before injecting.  Idempotent — a no-op if VTI is
    /// already on.
    pub fn ensure_vti_enabled(child_pid: u32) -> bool {
        let _console_guard = portable_pty::console_state_lock();
        unsafe {
            let had_console = GetConsoleWindow() != 0;
            if !free_and_attach(child_pid, "ensure_vti_enabled") {
                if had_console { reattach_parent_console(); }
                return false;
            }

            let conin: [u16; 7] = [
                'C' as u16, 'O' as u16, 'N' as u16,
                'I' as u16, 'N' as u16, '$' as u16, 0,
            ];
            let handle = CreateFileW(
                conin.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null(),
            );

            if handle == INVALID_HANDLE || handle == 0 {
                debug_log("ensure_vti_enabled: CreateFileW(CONIN$) FAILED");
                detach_console();
                if had_console { reattach_parent_console(); }
                return false;
            }

            #[link(name = "kernel32")]
            extern "system" {
                fn GetConsoleMode(hConsoleHandle: *mut c_void, lpMode: *mut u32) -> i32;
                fn SetConsoleMode(hConsoleHandle: *mut c_void, dwMode: u32) -> i32;
            }
            let h = handle as *mut c_void;
            let mut mode: u32 = 0;
            let mut ok = GetConsoleMode(h, &mut mode) != 0;
            if ok {
                let desired = mode | ENABLE_VIRTUAL_TERMINAL_INPUT;
                if desired != mode {
                    ok = SetConsoleMode(h, desired) != 0;
                    debug_log(&format!("ensure_vti_enabled: pid={} mode 0x{:04X} -> 0x{:04X} ok={}", child_pid, mode, desired, ok));
                }
            } else {
                debug_log("ensure_vti_enabled: GetConsoleMode FAILED");
            }

            CloseHandle(handle);
            detach_console();
            if had_console { reattach_parent_console(); }

            ok
        }
    }

    /// Inject a mouse event into a child process's console input buffer.
    ///
    /// Performs the full cycle: FreeConsole → AttachConsole(pid) → open CONIN$
    /// → WriteConsoleInputW → CloseHandle → FreeConsole.
    ///
    /// Console handles are pseudo-handles that are invalidated by FreeConsole,
    /// so we must do the entire cycle atomically for each event.
    ///
    /// `reattach`: if true, re-attaches to original console after injection
    /// (needed for app/standalone mode where crossterm uses the console).
    /// Server mode should pass false to avoid conhost cycling.
    pub fn send_mouse_event(
        child_pid: u32,
        col: i16,
        row: i16,
        button_state: u32,
        event_flags: u32,
        reattach: bool,
    ) -> bool {
        // Throttle drag events to ~60fps to avoid excessive console attach/detach cycling
        if event_flags & MOUSE_MOVED != 0 {
            if let Ok(mut guard) = LAST_DRAG_INJECT.lock() {
                if let Some(t) = *guard {
                    if t.elapsed() < DRAG_THROTTLE {
                        return false;
                    }
                }
                *guard = Some(Instant::now());
            }
        }

        let _console_guard = portable_pty::console_state_lock();
        unsafe {
            // Check if we currently own a console (app mode yes, server mode no after first call)
            let had_console = reattach && GetConsoleWindow() != 0;

            // Detach from the current console and attach to the child's.
            if !free_and_attach(child_pid, "send_mouse_event") {
                if had_console { reattach_parent_console(); }
                return false;
            }

            // Open the console input buffer
            let conin: [u16; 7] = [
                'C' as u16, 'O' as u16, 'N' as u16,
                'I' as u16, 'N' as u16, '$' as u16, 0,
            ];
            let handle = CreateFileW(
                conin.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null(),
            );

            if handle == INVALID_HANDLE || handle == 0 {
                let err = GetLastError();
                debug_log(&format!("send_mouse_event: CreateFileW(CONIN$) FAILED err={}", err));
                detach_console();
                if had_console { reattach_parent_console(); }
                return false;
            }

            // Temporarily ensure ENABLE_MOUSE_INPUT is set on the console so
            // mouse events are delivered to the foreground process.  Save and
            // restore original mode to prevent polluting the child's console
            // state (which would confuse query_mouse_input_enabled).
            {
                // Re-use the top-level GetConsoleMode/SetConsoleMode declarations
                // (they use *mut c_void for the handle parameter).
                #[link(name = "kernel32")]
                extern "system" {
                    fn GetConsoleMode(hConsoleHandle: *mut c_void, lpMode: *mut u32) -> i32;
                    fn SetConsoleMode(hConsoleHandle: *mut c_void, dwMode: u32) -> i32;
                }
                let mut mode: u32 = 0;
                let h = handle as *mut c_void;
                if GetConsoleMode(h, &mut mode) != 0 {
                    let desired = (mode | ENABLE_MOUSE_INPUT | ENABLE_EXTENDED_FLAGS)
                                  & !ENABLE_QUICK_EDIT_MODE;
                    if desired != mode {
                        SetConsoleMode(h, desired);
                    }
                }
            }

            // Write the mouse event
            let record = INPUT_RECORD {
                event_type: MOUSE_EVENT,
                _padding: 0,
                event: MOUSE_EVENT_RECORD {
                    mouse_position: COORD { x: col, y: row },
                    button_state,
                    control_key_state: 0,
                    event_flags,
                },
            };
            let mut written: u32 = 0;
            let result = WriteConsoleInputW(handle, &record, 1, &mut written);
            let write_err = GetLastError();

            debug_log(&format!("send_mouse_event: pid={} ({},{}) btn=0x{:X} flags=0x{:X} => ok={} written={} err={}",
                child_pid, col, row, button_state, event_flags, result, written, write_err));

            // Clean up: close handle, detach from child's console
            CloseHandle(handle);
            detach_console();
            // Only re-attach if we had our own console (app/standalone mode)
            // Server mode: leave detached to avoid conhost cycling
            if had_console {
                reattach_parent_console();
            }

            result != 0
        }
    }

    /// Query whether the child process's console input has
    /// ENABLE_MOUSE_INPUT (0x0010) set.
    ///
    /// When this flag is ON, the child uses ReadConsoleInputW to read
    /// MOUSE_EVENT INPUT_RECORDs (crossterm/ratatui apps).  When OFF, the
    /// child reads input as text (ReadConsole/ReadFile) and expects VT
    /// mouse sequences delivered as KEY_EVENT records (nvim, vim).
    pub fn query_mouse_input_enabled(child_pid: u32) -> Option<bool> {
        query_console_input_mode(child_pid).map(|mode| (mode & ENABLE_MOUSE_INPUT) != 0)
    }

    /// The child console's whole input mode word (issue #613).
    ///
    /// `query_mouse_input_enabled` only ever needed one bit, but the shape of
    /// the WHOLE word is what tells a considered change apart from a wholesale
    /// overwrite.  libuv's `uv_tty_set_mode(UV_TTY_MODE_RAW)` assigns
    /// `ENABLE_WINDOW_INPUT | ENABLE_VIRTUAL_TERMINAL_INPUT` over the entire
    /// word rather than clearing individual bits, so a pane whose mode reads
    /// exactly `0x0208` has been raw-moded by a node process, not narrowed by
    /// an application that decided it no longer wants the mouse.  See
    /// `window_ops::console_mode_is_libuv_raw`.
    pub fn query_console_input_mode(child_pid: u32) -> Option<u32> {
        let _console_guard = portable_pty::console_state_lock();
        unsafe {
            let had_console = GetConsoleWindow() != 0;
            if !free_and_attach(child_pid, "query_console_input_mode") {
                if had_console { reattach_parent_console(); }
                return None;
            }

            let conin: [u16; 7] = [
                'C' as u16, 'O' as u16, 'N' as u16,
                'I' as u16, 'N' as u16, '$' as u16, 0,
            ];
            let handle = CreateFileW(
                conin.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null(),
            );

            if handle == INVALID_HANDLE || handle == 0 {
                debug_log("query_console_input_mode: CreateFileW(CONIN$) FAILED");
                detach_console();
                if had_console { reattach_parent_console(); }
                return None;
            }

            #[link(name = "kernel32")]
            extern "system" {
                fn GetConsoleMode(hConsoleHandle: *mut c_void, lpMode: *mut u32) -> i32;
            }
            let mut mode: u32 = 0;
            let ok = GetConsoleMode(handle as *mut c_void, &mut mode);

            CloseHandle(handle);
            detach_console();
            if had_console { reattach_parent_console(); }

            if ok == 0 {
                debug_log("query_console_input_mode: GetConsoleMode FAILED");
                return None;
            }

            debug_log(&format!("query_console_input_mode: pid={} mode=0x{:04X} ENABLE_MOUSE_INPUT={}",
                child_pid, mode, (mode & ENABLE_MOUSE_INPUT) != 0));
            Some(mode)
        }
    }

    /// Members of the console that actually receives input for this pane.
    /// A descendant may own a private pseudoconsole (a TUI tool subprocess),
    /// so process ancestry alone cannot select the mouse injection transport.
    pub fn query_console_process_ids(child_pid: u32) -> Option<Vec<u32>> {
        let _console_guard = portable_pty::console_state_lock();
        unsafe {
            let had_console = GetConsoleWindow() != 0;
            if !free_and_attach(child_pid, "query_console_process_ids") {
                if had_console { reattach_parent_console(); }
                return None;
            }
            let mut pids = vec![0u32; 64];
            let mut n = GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32);
            if n as usize > pids.len() {
                pids.resize(n as usize, 0);
                n = GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32);
            }
            detach_console();
            if had_console { reattach_parent_console(); }
            if n == 0 || n as usize > pids.len() { return None; }
            pids.truncate(n as usize);
            Some(pids)
        }
    }

    /// Inject a VT escape sequence into a child process's console input buffer
    /// as a series of KEY_EVENT records.
    ///
    /// This bypasses ConPTY's VT input parser entirely — the raw characters of
    /// the escape sequence are delivered directly to the foreground process
    /// (e.g. wsl.exe) as keyboard input.  wsl.exe forwards them to the Linux
    /// PTY, where the terminal application (e.g. htop) interprets them as
    /// mouse events.
    ///
    /// This is more reliable than writing to the PTY master pipe because
    /// ConPTY's input engine may not correctly handle SGR mouse sequences
    /// written to hInput.
    pub fn send_vt_sequence(child_pid: u32, sequence: &[u8]) -> bool {
        let _console_guard = portable_pty::console_state_lock();
        unsafe {
            let had_console = GetConsoleWindow() != 0;
            if !free_and_attach(child_pid, "send_vt_sequence") {
                if had_console { reattach_parent_console(); }
                return false;
            }

            let conin: [u16; 7] = [
                'C' as u16, 'O' as u16, 'N' as u16,
                'I' as u16, 'N' as u16, '$' as u16, 0,
            ];
            let handle = CreateFileW(
                conin.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null(),
            );

            if handle == INVALID_HANDLE || handle == 0 {
                detach_console();
                if had_console { reattach_parent_console(); }
                return false;
            }

            // Save original console mode, temporarily set VTI for injection,
            // then restore after writing.  This prevents mode pollution which
            // would confuse the query_mouse_input_enabled() heuristic used to
            // distinguish console-API apps (crossterm) from VT apps (nvim).
            #[link(name = "kernel32")]
            extern "system" {
                fn GetConsoleMode(hConsoleHandle: *mut c_void, lpMode: *mut u32) -> i32;
                fn SetConsoleMode(hConsoleHandle: *mut c_void, dwMode: u32) -> i32;
            }
            let h = handle as *mut c_void;
            let mut original_mode: u32 = 0;
            let got_mode = GetConsoleMode(h, &mut original_mode) != 0;
            // Issue #604: touch ONLY ENABLE_VIRTUAL_TERMINAL_INPUT, and only
            // when it is actually missing.
            //
            // This used to also set ENABLE_EXTENDED_FLAGS and clear
            // ENABLE_QUICK_EDIT_MODE, then restore the saved mode after the
            // write.  Neither bit has anything to do with putting KEY_EVENT
            // records into an input buffer, and toggling quick edit is not
            // free: conhost derives "is this client tracking the mouse" from
            // the console input mode, so every set/restore pair was mirrored
            // back up the ConPTY into the PANE'S OUTPUT as `ESC[?1003;1006h`
            // immediately followed by `ESC[?1003;1006l`.  psmux's own vt100
            // parser applied both, and since DECRST 1003 clears the mouse
            // protocol (tmux does the same, input.c: `case 1000: case 1001:
            // case 1002: case 1003: screen_write_mode_clear(sctx,
            // ALL_MOUSE_MODES)`), the trailing DECRST wiped the mode the
            // application had really asked for.  nvim running under wsl.exe
            // enables 1002+1006, so from the very first forwarded mouse event
            // onward `mouse_protocol_mode()` read None and the bridge gate in
            // window_ops::inject_mouse_combined suppressed every later click:
            // clicking in nvim inside WSL stopped moving the cursor (#604).
            //
            // Measured on this tree: the pane raw stream (PSMUX_PANE_RAW=1)
            // showed exactly one `ESC[?1003;1006h ESC[?1003;1006l` pair per
            // injected event, and the pane's mouse mode went ButtonMotion ->
            // None across the first one.
            let mut restore_mode = false;
            if got_mode && (original_mode & 0x0200 /*ENABLE_VIRTUAL_TERMINAL_INPUT*/) == 0 {
                if SetConsoleMode(h, original_mode | 0x0200) != 0 {
                    restore_mode = true;
                }
            }

            // Build KEY_EVENT records for each byte of the VT sequence.
            // Each record is a "key down" event with the character set.
            const KEY_EVENT: u16 = 0x0001;

            #[repr(C)]
            #[derive(Copy, Clone)]
            struct KEY_EVENT_RECORD {
                key_down: i32,
                repeat_count: u16,
                virtual_key_code: u16,
                virtual_scan_code: u16,
                u_char: u16,       // UnicodeChar
                control_key_state: u32,
            }

            #[repr(C)]
            struct KEY_INPUT_RECORD {
                event_type: u16,
                _padding: u16,
                event: KEY_EVENT_RECORD,
            }

            // Build the array of input records
            let mut records: Vec<KEY_INPUT_RECORD> = Vec::with_capacity(sequence.len());
            for &byte in sequence {
                records.push(KEY_INPUT_RECORD {
                    event_type: KEY_EVENT,
                    _padding: 0,
                    event: KEY_EVENT_RECORD {
                        key_down: 1,
                        repeat_count: 1,
                        virtual_key_code: 0,
                        virtual_scan_code: 0,
                        u_char: byte as u16,
                        control_key_state: 0,
                    },
                });
            }

            let mut written: u32 = 0;
            let result = WriteConsoleInputW(
                handle,
                records.as_ptr() as *const INPUT_RECORD,
                records.len() as u32,
                &mut written,
            );

            // Restore original console mode to prevent pollution, but only if
            // we actually changed it (#604: a redundant SetConsoleMode is a
            // mouse-registration event as far as conhost is concerned).
            if restore_mode {
                SetConsoleMode(h, original_mode);
            }

            CloseHandle(handle);
            detach_console();
            if had_console {
                reattach_parent_console();
            }

            result != 0
        }
    }

    /// Issue #473: deliver a VT response string (XTVERSION, the OSC 4/10/11
    /// colour replies, anything psmux has to answer a pane's own query with)
    /// into that child's console input buffer as KEY_EVENT records.
    ///
    /// ConPTY consumes a complete OSC sequence written to the pseudoconsole
    /// input pipe before the child can read it, so `pane.writer` cannot carry
    /// these replies; `WriteConsoleInputW` bypasses ConPTY's VT input parser
    /// entirely.  The pane is also created with `PSEUDOCONSOLE_WIN32_INPUT_MODE`,
    /// where a raw VT response wedges the win32 input parser (issue #313), which
    /// is the second reason the pipe is not an option here.
    ///
    /// The text is encoded as UTF-16 so a reply carrying non-ASCII survives, and
    /// a bare `\n` becomes `\r` because that is what the console input buffer
    /// means by a line break.  A VT response contains neither, but this is also
    /// the transport a future paste would use, so the normalisation stays.
    ///
    /// Named for what it does since #597: it was `send_bracketed_paste(pid,
    /// text, bracket)` with exactly one caller that always passed
    /// `bracket = false`, so the paste brackets were dead code and the name put
    /// "paste" in front of every injected reply in the debug log, which sent a
    /// reporter looking at the paste path for a mouse and XTVERSION problem.
    pub fn send_vt_response(child_pid: u32, text: &str) -> bool {
        inject_vt_text(child_pid, text, false)
    }

    /// Deliver a REPLY to a pane's own terminal query (OSC 4/10/11, the
    /// `?997` scheme answer, XTVERSION) the way [`send_vt_response`] does, but
    /// only while the child's console is reading VT input.
    ///
    /// The mode is read on the same attached `CONIN$` handle, under the same
    /// console lock, immediately before the write, so it is the mode the
    /// records land in.  A child that is not reading VT would take the reply
    /// as keystrokes (issue #623: Far Manager's command line got a `\` and its
    /// autocompletion list ate the next F10), so the reply is withheld and
    /// false is returned; callers log it as lost.  See
    /// [`crate::window_ops::mode_reads_vt_replies`] for the measurements.
    pub fn send_vt_reply(child_pid: u32, text: &str) -> bool {
        inject_vt_text(child_pid, text, true)
    }

    fn inject_vt_text(child_pid: u32, text: &str, reply: bool) -> bool {
        let _console_guard = portable_pty::console_state_lock();
        unsafe {
            let had_console = GetConsoleWindow() != 0;
            if !free_and_attach(child_pid, "send_vt_response") {
                if had_console { reattach_parent_console(); }
                return false;
            }

            let conin: [u16; 7] = [
                'C' as u16, 'O' as u16, 'N' as u16,
                'I' as u16, 'N' as u16, '$' as u16, 0,
            ];
            let handle = CreateFileW(
                conin.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null(),
            );

            if handle == INVALID_HANDLE || handle == 0 {
                let err = GetLastError();
                debug_log(&format!("send_vt_response: CreateFileW(CONIN$) FAILED err={}", err));
                detach_console();
                if had_console { reattach_parent_console(); }
                return false;
            }

            if reply {
                #[link(name = "kernel32")]
                extern "system" {
                    fn GetConsoleMode(hConsoleHandle: *mut c_void, lpMode: *mut u32) -> i32;
                }
                let mut mode: u32 = 0;
                // A mode that cannot be read is no evidence either way, so
                // the reply goes out as it always did.
                if GetConsoleMode(handle as *mut c_void, &mut mode) != 0
                    && !crate::window_ops::mode_reads_vt_replies(mode)
                {
                    debug_log(&format!(
                        "send_vt_reply: pid={} mode=0x{:04X} is not reading VT input, reply of {} bytes withheld (#623)",
                        child_pid, mode, text.len()
                    ));
                    CloseHandle(handle);
                    detach_console();
                    if had_console { reattach_parent_console(); }
                    return false;
                }
            }

            const KEY_EVENT: u16 = 0x0001;

            #[repr(C)]
            #[derive(Copy, Clone)]
            struct KEY_EVENT_RECORD {
                key_down: i32,
                repeat_count: u16,
                virtual_key_code: u16,
                virtual_scan_code: u16,
                u_char: u16,
                control_key_state: u32,
            }

            #[repr(C)]
            struct KEY_INPUT_RECORD {
                event_type: u16,
                _padding: u16,
                event: KEY_EVENT_RECORD,
            }

            // Collect all UTF-16 code units to send
            let mut chars: Vec<u16> = Vec::new();
            // Encode the reply as UTF-16, normalizing \n → \r for the
            // console input buffer (Windows apps expect CR for line breaks;
            // PSReadLine and other readline implementations treat \r as Enter).
            let mut prev_cr = false;
            for c in text.chars() {
                if c == '\n' {
                    if !prev_cr {
                        // Bare \n → \r
                        chars.push('\r' as u16);
                    }
                    // If preceded by \r, the \r was already pushed; skip this \n
                    prev_cr = false;
                    continue;
                }
                prev_cr = c == '\r';
                let mut buf = [0u16; 2];
                let encoded = c.encode_utf16(&mut buf);
                for &unit in encoded.iter() {
                    chars.push(unit);
                }
            }

            // Build KEY_EVENT records (key-down only; key-up not needed for
            // console input injection — only key-down events carry characters).
            let mut records: Vec<KEY_INPUT_RECORD> = Vec::with_capacity(chars.len());
            for &wch in &chars {
                records.push(KEY_INPUT_RECORD {
                    event_type: KEY_EVENT,
                    _padding: 0,
                    event: KEY_EVENT_RECORD {
                        key_down: 1,
                        repeat_count: 1,
                        virtual_key_code: 0,
                        virtual_scan_code: 0,
                        u_char: wch,
                        control_key_state: 0,
                    },
                });
            }

            // WriteConsoleInputW can perform partial writes (returns fewer
            // records than requested).  Retry in a loop so that large pastes
            // are delivered in full; without this the closing bracket sequence
            // can be silently dropped, breaking bracket paste mode in the
            // child application.
            //
            // For very large pastes, the console input buffer may fill up.
            // We limit each write to CHUNK_SIZE records and yield briefly
            // between chunks to let the consumer (PSReadLine etc.) drain.
            const CHUNK_SIZE: usize = 2048;
            let mut offset: usize = 0;
            let mut last_result: i32 = 1;
            while offset < records.len() {
                let mut written: u32 = 0;
                let remaining = (records.len() - offset).min(CHUNK_SIZE);
                last_result = WriteConsoleInputW(
                    handle,
                    records[offset..].as_ptr() as *const INPUT_RECORD,
                    remaining as u32,
                    &mut written,
                );
                if last_result == 0 || written == 0 {
                    // Brief yield and retry once (buffer may temporarily be full)
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    last_result = WriteConsoleInputW(
                        handle,
                        records[offset..].as_ptr() as *const INPUT_RECORD,
                        remaining as u32,
                        &mut written,
                    );
                    if last_result == 0 || written == 0 {
                        break;
                    }
                }
                offset += written as usize;
                // Yield between chunks to let the consumer drain the buffer
                if offset < records.len() && remaining >= CHUNK_SIZE {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }

            debug_log(&format!("send_vt_response: pid={} text_len={} records={} written={} ok={}",
                child_pid, text.len(), records.len(), offset, last_result != 0));

            CloseHandle(handle);
            detach_console();
            if had_console {
                reattach_parent_console();
            }

            last_result != 0 && offset == records.len()
        }
    }

    /// Deliver a bracketed paste (`ESC[200~` + `text` + `ESC[201~`) into
    /// `child_pid`'s console input as `KEY_EVENT` records: the injection route
    /// of issue #684.  Called on the pane writer thread
    /// (`pane::spawn_pane_write_queue_with`), never on the server thread.
    ///
    /// `AttachConsole` is per PROCESS, so the attach is serialised with every
    /// other console identity change and ConPTY spawn by the process wide
    /// `portable_pty::console_state_lock`, like every dance in this module.
    /// The synchronous injection this replaces held that lock for the whole
    /// paste (2048 records, then a 5 ms pause, 650 times for 1.3 MB), so a
    /// mouse injection, a terminal query reply, a spawn or the next paste's
    /// route probe on the server thread waited for seconds behind it.  Here
    /// the lock is held for ONE chunk at a time: attach, open `CONIN$`, write
    /// at most 2048 records, close, detach, release, and the pause between
    /// chunks runs outside it.  The attach cannot be kept across the pause:
    /// a `CONIN$` handle opened while attached is refused by
    /// `WriteConsoleInputW` with ERROR_INVALID_HANDLE once the process has
    /// detached (measured on 26200), so the handle cannot outlive the lock.
    ///
    /// Streams the records a chunk at a time (`pane::drive_paste_inject`), so
    /// no record array the size of the paste is built.  Stops at the next chunk
    /// once `abort` is set (the pane dropped its writer).  A chunk whose attach
    /// fails ends the injection with the offset reached, and the caller sends
    /// the rest through the pipe.
    pub fn inject_paste(
        child_pid: u32,
        text: &str,
        abort: &std::sync::atomic::AtomicBool,
    ) -> crate::pane::PasteInjectResult {
        const KEY_EVENT: u16 = 0x0001;
        #[repr(C)]
        #[derive(Copy, Clone)]
        struct KEY_EVENT_RECORD {
            key_down: i32,
            repeat_count: u16,
            virtual_key_code: u16,
            virtual_scan_code: u16,
            u_char: u16,
            control_key_state: u32,
        }
        #[repr(C)]
        #[derive(Copy, Clone)]
        struct KEY_INPUT_RECORD {
            event_type: u16,
            _padding: u16,
            event: KEY_EVENT_RECORD,
        }
        let mut records: Vec<KEY_INPUT_RECORD> = Vec::with_capacity(crate::pane::INJECT_CHUNK);
        let mut last_err = 0u32;
        let r = crate::pane::drive_paste_inject(text, abort, crate::pane::INJECT_PAUSE, |units| {
            records.clear();
            records.extend(units.iter().map(|&wch| KEY_INPUT_RECORD {
                event_type: KEY_EVENT,
                _padding: 0,
                event: KEY_EVENT_RECORD {
                    key_down: 1,
                    repeat_count: 1,
                    virtual_key_code: 0,
                    virtual_scan_code: 0,
                    u_char: wch,
                    control_key_state: 0,
                },
            }));
            // One attach per chunk, under the console lock, released before
            // the pause that follows.
            let _console_guard = portable_pty::console_state_lock();
            unsafe {
                let had_console = GetConsoleWindow() != 0;
                if !free_and_attach(child_pid, "inject_paste") {
                    last_err = GetLastError();
                    if had_console { reattach_parent_console(); }
                    return None;
                }
                let conin: [u16; 7] = [
                    'C' as u16, 'O' as u16, 'N' as u16,
                    'I' as u16, 'N' as u16, '$' as u16, 0,
                ];
                let handle = CreateFileW(
                    conin.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null(),
                );
                let mut result = None;
                if handle == INVALID_HANDLE || handle == 0 {
                    last_err = GetLastError();
                    debug_log(&format!("inject_paste: CreateFileW(CONIN$) FAILED err={}", last_err));
                } else {
                    let mut written: u32 = 0;
                    if WriteConsoleInputW(
                        handle,
                        records.as_ptr() as *const INPUT_RECORD,
                        records.len() as u32,
                        &mut written,
                    ) != 0 {
                        result = Some(written as usize);
                    } else {
                        last_err = GetLastError();
                    }
                    CloseHandle(handle);
                }
                detach_console();
                if had_console { reattach_parent_console(); }
                result
            }
        });
        debug_log(&format!(
            "inject_paste: pid={} text_len={} consumed={} complete={} last_err={}",
            child_pid, text.len(), r.consumed, r.complete, last_err
        ));
        r
    }

    /// Issue #597: record a reply psmux had to answer a pane's query with and
    /// could not deliver.
    ///
    /// A reply that cannot be injected is lost on Windows, because the pane's
    /// input pipe does not carry an OSC or a DCS past ConPTY (measured).  It
    /// used to vanish with nothing in the log, which is how a reporter spent a
    /// week on the wrong half of the problem.  One line under
    /// `PSMUX_MOUSE_DEBUG=1` now names the pane, the kind and the size.
    pub fn log_lost_reply(child_pid: Option<u32>, kind: &str, len: usize) {
        debug_log(&format!(
            "{} reply LOST: {} bytes for pid={:?} could not be injected, and \
             ConPTY consumes a reply of this shape written to the pane input \
             pipe, so there is no second channel on this platform",
            kind, len, child_pid
        ));
    }

    /// Log a batch of a pane's output that asked more queries than the pane
    /// captures between two drains (`vt100::MAX_PENDING_QUERIES`): the ones
    /// past the bound were left unanswered.  No real program asks that many,
    /// so a missing reply with this line next to it was dropped on purpose.
    pub fn log_query_bound(pane_id: usize, bound: usize) {
        debug_log(&format!(
            "pane {} asked {} or more queries in one batch; any past {} were not answered",
            pane_id, bound, bound
        ));
    }

    /// CTRL_C_EVENTs this process has received while attached to a pane
    /// console (counted by `survive_ctrl_c_while_attached`).
    pub(crate) static CTRL_C_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// How long `CtrlCPress::byte_written` waits for conhost to raise the
    /// CTRL_C_EVENT from the 0x03 before it broadcasts one itself.
    pub const CTRL_C_VERIFY: std::time::Duration = std::time::Duration::from_millis(100);

    /// The result of `send_ctrl_c_event`.  When the pane console converts the
    /// 0x03 itself (issue #1156) this process is still attached to that
    /// console and holds the console lock: write the byte, then call
    /// `byte_written`, which confirms the signal arrived or raises it.
    /// Dropping it without that call just detaches (for a call site that
    /// writes the byte somewhere else, later).
    #[must_use = "write the 0x03, then call byte_written()"]
    pub struct CtrlCPress {
        pending: Option<PendingCtrlC>,
    }

    struct PendingCtrlC {
        _lock: std::sync::RwLockWriteGuard<'static, ()>,
        had_console: bool,
        child_pid: u32,
        seen_before: u64,
    }

    impl CtrlCPress {
        fn done() -> Self {
            CtrlCPress { pending: None }
        }

        /// The call site has written the 0x03 to the pane.  Wait up to
        /// `CTRL_C_VERIFY` for the CTRL_C_EVENT conhost raises from it; if
        /// none comes (the byte was held or lost on the way), broadcast one,
        /// so the press interrupts exactly once either way.
        pub fn byte_written(mut self) {
            let Some(p) = self.pending.take() else { return };
            let t0 = std::time::Instant::now();
            let arrived = wait_for_conhost_ctrl_c(&CTRL_C_SEEN, p.seen_before, CTRL_C_VERIFY);
            unsafe {
                if arrived {
                    debug_log(&format!("ctrl_c: conhost raised CTRL_C_EVENT from the 0x03 after {} us (pid={})", t0.elapsed().as_micros(), p.child_pid));
                } else {
                    #[link(name = "kernel32")]
                    extern "system" {
                        fn GenerateConsoleCtrlEvent(ctrl_event: u32, process_group_id: u32) -> i32;
                    }
                    set_ctrl_c_ignore(true);
                    let ok = GenerateConsoleCtrlEvent(0, 0);
                    debug_log(&format!("ctrl_c: no CTRL_C_EVENT {} ms after the 0x03 (pid={}): FALLBACK broadcast ok={}", CTRL_C_VERIFY.as_millis(), p.child_pid, ok));
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                detach_console();
                if !arrived { set_ctrl_c_ignore(false); }
                if p.had_console { reattach_parent_console(); }
            }
        }
    }

    impl Drop for CtrlCPress {
        fn drop(&mut self) {
            if let Some(p) = self.pending.take() {
                unsafe {
                    detach_console();
                    if p.had_console { reattach_parent_console(); }
                }
            }
        }
    }

    /// True once `seen` moves past `before` (the survive handler counted the
    /// CTRL_C_EVENT conhost raised from the 0x03), false when `limit` passes
    /// first and the caller must broadcast instead.
    pub(crate) fn wait_for_conhost_ctrl_c(seen: &std::sync::atomic::AtomicU64, before: u64, limit: Duration) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        let t0 = std::time::Instant::now();
        loop {
            if seen.load(SeqCst) != before { return true; }
            if t0.elapsed() >= limit { return false; }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    unsafe fn set_ctrl_c_ignore(ignore: bool) {
        type HandlerRoutine = unsafe extern "system" fn(u32) -> i32;
        #[link(name = "kernel32")]
        extern "system" {
            fn SetConsoleCtrlHandler(handler: Option<HandlerRoutine>, add: i32) -> i32;
        }
        SetConsoleCtrlHandler(None, if ignore { 1 } else { 0 });
    }

    /// What one Ctrl+C press needs on a pane console, decided from the
    /// console input mode and whether the foreground is a shell.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum CtrlCPlan {
        /// ENABLE_PROCESSED_INPUT is on: conhost turns the raw 0x03 into the
        /// CTRL_C_EVENT itself, the way the tty line discipline turns it into
        /// SIGINT under tmux.  No broadcast, or the program sees two (#1156).
        ByteSignals,
        /// Raw mode with a live non shell app (vim, Copilot CLI): it reads
        /// the 0x03 as a key and decides; a signal would kill it.
        ByteOnly,
        /// Raw mode at a shell prompt (PSReadLine): the byte alone is just a
        /// key, so raise the signal with PROCESSED_INPUT on for its duration.
        BroadcastRawShell,
    }

    pub fn ctrl_c_broadcast_plan(console_mode: u32, fg_is_shell: bool) -> CtrlCPlan {
        const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
        if console_mode & ENABLE_PROCESSED_INPUT != 0 {
            CtrlCPlan::ByteSignals
        } else if fg_is_shell {
            CtrlCPlan::BroadcastRawShell
        } else {
            CtrlCPlan::ByteOnly
        }
    }

    #[cfg(test)]
    #[path = "../../../tests-rs/test_issue1156_ctrl_c_once.rs"]
    mod tests_issue1156_ctrl_c_once;

    /// Send a CTRL_C_EVENT to all processes on the child's console.
    ///
    /// TUI applications (pstop, btop, etc.) often disable ENABLE_PROCESSED_INPUT
    /// on the ConPTY console and fail to restore it on exit.  When this flag is
    /// off, writing 0x03 to the ConPTY input pipe no longer generates a
    /// CTRL_C_EVENT signal — the byte is delivered as a regular key event that
    /// most programs ignore.
    ///
    /// This function works around the issue by:
    ///   1. Attaching to the child's hidden ConPTY console
    ///   2. Re-enabling ENABLE_PROCESSED_INPUT if it was cleared
    ///   3. Calling GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0)
    ///
    /// The combination ensures Ctrl+C delivers a signal to shells and cooked
    /// console apps regardless of what a previous TUI application did to the
    /// console mode.
    ///
    /// EXCEPTION: when the pane's foreground process is a *live* raw-mode TUI
    /// (e.g. Copilot CLI, vim) that has cleared ENABLE_PROCESSED_INPUT to read
    /// Ctrl+C itself, this function skips the signal so the raw 0x03 byte the
    /// caller writes to the PTY reaches the app, which decides copy-vs-interrupt.
    /// (Call sites write the raw 0x03 either just before or just after invoking
    /// this function; the skip behavior is correct regardless of that ordering.)
    /// See `process_info::foreground_is_shell`.
    ///
    /// Issue #1156: when the pane console ALREADY has ENABLE_PROCESSED_INPUT
    /// set, the raw 0x03 the call site writes is itself turned into a
    /// console wide CTRL_C_EVENT by conhost, exactly like a key press in a
    /// real console window.  Broadcasting another one on top made every
    /// cooked program (python, node, .NET, ping) see TWO interrupts per
    /// Ctrl+C, and programs that treat the second one as "force quit" died.
    /// So the broadcast now fires only when it is the thing that turns the
    /// press into a signal, i.e. when PROCESSED_INPUT is off (see
    /// `ctrl_c_broadcast_plan`).
    pub fn send_ctrl_c_event(child_pid: u32, reattach: bool) -> CtrlCPress {
        const CTRL_C_EVENT: u32 = 0;
        const ENABLE_PROCESSED_INPUT: u32 = 0x0001;

        type HandlerRoutine = unsafe extern "system" fn(u32) -> i32;

        #[link(name = "kernel32")]
        extern "system" {
            fn SetConsoleCtrlHandler(
                handler: Option<HandlerRoutine>,
                add: i32,
            ) -> i32;
            fn GenerateConsoleCtrlEvent(
                ctrl_event: u32,
                process_group_id: u32,
            ) -> i32;
            fn GetConsoleMode(h: *mut c_void, mode: *mut u32) -> i32;
            fn SetConsoleMode(h: *mut c_void, mode: u32) -> i32;
            fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        }

        // Always log to file for Ctrl+C events (critical signal path).
        fn log(msg: &str) {
            debug_log(&format!("ctrl_c: {}", msg));
        }

        // Decide up-front whether the pane's foreground process wants a console
        // interrupt (shells / VT bridges / bare prompt) or is a live raw-mode
        // TUI that should receive raw 0x03 itself (Copilot CLI, vim, ...).
        // Unknown (snapshot failure) falls back to `true` so we preserve the
        // established interrupt behavior (#338 line-cancel, #346 ping).  This
        // process-tree walk does not touch our console, so it is done before
        // the FreeConsole/AttachConsole dance below.
        // One fresh process table for this whole decision; every
        // classifier below reads it instead of walking the system again.
        let _pinned = crate::platform::process_info::pin_fresh();
        let fg_is_shell = crate::platform::process_info::foreground_is_shell(child_pid)
            .unwrap_or(true);

        // Issue #638: keep the IDENTITY of the process that classification was
        // based on, not just its verdict.  Once we are attached below we can
        // check whether the console-wide broadcast is even able to reach it;
        // see `process_info::broadcast_can_reach_foreground`.  Resolved here,
        // off the same fresh snapshot and before the console dance, so the
        // verdict and the identity describe the same moment.
        let fg_leaf_pid = crate::platform::process_info::foreground_leaf_pid(child_pid);

        // Issue #491: a VT bridge (wsl.exe, ssh.exe) reads raw bytes from its
        // console and forwards 0x03 into the guest as SIGINT itself, so the
        // console-wide CTRL_C_EVENT broadcast below is redundant for it — and
        // fatal when the bridge was launched from a Cygwin/MSYS shell (Git
        // Bash, MSYS2, Cygwin): the shell reacts to the broadcast by
        // delivering SIGINT to its native foreground child, which the Cygwin
        // runtime implements as a hard kill of wsl.exe.  Deliver only the raw
        // 0x03 the call site writes and skip the signal.
        // When a bridge guard below decides "raw 0x03 only", the byte must
        // actually ARRIVE as input.  If the pane console is in cooked mode at
        // that moment (the shell restored PROCESSED_INPUT while waiting on an
        // external command — measured 0x01F7 during the WSL boot window),
        // conhost itself converts the delivered ^C into a console-wide
        // CTRL_C_EVENT and the shell aborts the launch it is waiting on: the
        // WSL session dies with no psmux broadcast involved (reproduced with
        // every broadcast suppressed).  Stripping ENABLE_PROCESSED_INPUT
        // before the call site writes the byte makes conhost hand it over as
        // an input record instead; the bridge's relay reads it once attached.
        // No restore: the shell re-arms its own mode at the next prompt, and
        // the bridge sets its own mode when it takes the console.
        fn strip_processed_input(child_pid: u32, log: &dyn Fn(&str)) {
            const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
            #[link(name = "kernel32")]
            extern "system" {
                fn GetConsoleMode(h: *mut c_void, mode: *mut u32) -> i32;
                fn SetConsoleMode(h: *mut c_void, mode: u32) -> i32;
                fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
            }
            let _console_guard = portable_pty::console_state_lock();
            unsafe {
                let had_console = GetConsoleWindow() != 0;
                if !free_and_attach(child_pid, "strip_processed_input") {
                    if had_console { reattach_parent_console(); }
                    return;
                }
                // A plain native app on the console (ping under Git Bash) is
                // the legitimate recipient of conhost's Ctrl+C conversion —
                // stripping the flag then silences its interrupt (measured).
                let mut pids = [0u32; 64];
                let n = GetConsoleProcessList(pids.as_mut_ptr(), 64) as usize;
                crate::platform::process_info::repin_unless_known(&pids[..n.min(64)]);
                if n > 0 && crate::platform::process_info::console_has_plain_native_app(&pids[..n.min(64)]) {
                    log("plain native app on pane console: keep PROCESSED_INPUT so its interrupt still fires");
                    detach_console();
                    if had_console { reattach_parent_console(); }
                    return;
                }
                let conin: [u16; 7] = [
                    'C' as u16, 'O' as u16, 'N' as u16,
                    'I' as u16, 'N' as u16, '$' as u16, 0,
                ];
                let handle = CreateFileW(
                    conin.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null(),
                );
                if handle != INVALID_HANDLE && handle != 0 {
                    let mut mode: u32 = 0;
                    if GetConsoleMode(handle as *mut c_void, &mut mode) != 0
                        && mode & ENABLE_PROCESSED_INPUT != 0
                    {
                        SetConsoleMode(handle as *mut c_void, mode & !ENABLE_PROCESSED_INPUT);
                        log(&format!("stripped PROCESSED_INPUT (was 0x{:04X}) so the raw 0x03 arrives as input", mode));
                    }
                    CloseHandle(handle);
                }
                detach_console();
                if had_console { reattach_parent_console(); }
            }
        }

        // Issue #1024 follow up: ancestry alone does not decide.  A bridge on a
        // PRIVATE console (an `ssh -N` tunnel a TUI or tool started with its
        // own console) is out of the broadcast's reach, and stripping
        // PROCESSED_INPUT for it left a cooked pane with no interrupt at all
        // (measured: `for /l` in cmd, 0 of 6 interrupted).  When the bridge
        // is in the tree, the attached stage below reads the console's real
        // membership in the same attach the strip would have cost, and skips
        // the broadcast for both lethal shapes (bridge on the console, or a
        // Cygwin/MSYS shell on it).
        let bridge_in_tree = crate::platform::process_info::foreground_is_vt_bridge(child_pid)
            || crate::platform::process_info::has_vt_bridge_descendant(child_pid);
        if bridge_in_tree {
            log(&format!("vt-bridge in the tree under pid={}: console membership decides", child_pid));
        }

        // Issue #579, third guard: a bridge ANYWHERE in the pane's process
        // tree.  The leaf walk above resolves one chain by a highest-PID
        // heuristic, and Windows PIDs are not monotonic: prompt tooling
        // (oh-my-posh, starship) parks transient children under the pane
        // shell, so the walk can land on a sibling and classify a shell
        // while wsl.exe is live in the tree.  Native (non-Cygwin) chains
        // keep their PPID links intact, so the descendant BFS is reliable
        // exactly where the leaf heuristic is not.  A bridge in the tree
        // forwards the raw 0x03 into its guest itself; the broadcast is
        // redundant for it and fatal to it when it can reach it.  That BFS is
        // part of `bridge_in_tree` above; the attached stage decides.

        // Issue #579, boot-window guard (the reproduced kill): while the WSL
        // VM boots (~1-2s cold), the live wsl.exe processes are parented by
        // wslservice — NOT children of the pane shell — and not yet attached
        // to the pane console, so the leaf walk, the descendant BFS, and the
        // console-membership check below are ALL structurally blind to them.
        // The pane shell meanwhile has no visible children, so the foreground
        // resolution falls back to "bare shell prompt" and the broadcast
        // fires — and the shell reacts to CTRL_C_EVENT by aborting the launch
        // it is waiting on: the WSL session dies and the prompt returns
        // (measured: at-inject two live wsl.exe, console = {server, shell}
        // only, fg_is_shell=true, after = zero).  When the resolution came
        // from that childless fallback — exactly the attribution-blind state
        // — treat a bridge that STARTED INSIDE THAT WINDOW as potentially
        // ours and skip the broadcast.  Cost when it misfires: a legacy
        // cooked prompt loses the explicit line-cancel signal while some
        // unrelated WSL runs elsewhere; the raw 0x03 still reaches the pane.
        //
        // The age bound is load-bearing, not an optimization.  Unbounded
        // ("any bridge alive anywhere on the system"), this guard also fired
        // for a `wsl.exe` the user had left running in an unrelated window
        // for days: an ordinary idle pane is childless too — a pwsh blocked
        // in a builtin such as `Start-Sleep` has no child process — so
        // `foreground_fell_back_to_root` is true for it, and the guard then
        // stripped ENABLE_PROCESSED_INPUT (measured mode 0x01F7) and
        // delivered only the raw 0x03, which pwsh ignores mid-cmdlet, while
        // skipping the CTRL_C_EVENT that would have cancelled it.  Ctrl+C
        // silently stopped working in every shell pane on any machine with
        // WSL open.  The blindness this guard compensates for lasts only as
        // long as the cold boot: once the bridge is a real child on a real
        // console the descendant BFS and the console-membership check see it,
        // so bounding by age loses no protection.
        //
        // Age alone still let an unrelated bridge in.  One that some other
        // process started a few seconds ago is as fresh as a booting one: a
        // `git fetch` over SSH starts an `ssh.exe` that lives 2 to 4 s, and a
        // `wsl` or `ssh` typed in another pane or window is one too.  For 10 s
        // after each, Ctrl+C was lost in every childless pane, the same way as
        // with the stale bridge above (measured: 1 press in 24 on a machine
        // that pulls a repository over SSH once a minute, `ssh.exe` 2986 ms
        // old, the pwsh in `Start-Sleep` ran on).  Such a bridge is not
        // attribution blind: its parent is alive, and is the process that
        // started it.  Were that parent in this pane, the descendant BFS above
        // would have found the bridge and this guard would not run at all.  So
        // the scan leaves out a fresh bridge whose parent is alive, is no
        // younger than the bridge and is not `wslservice`.  It still counts
        // the shape described above (a bridge under `wslservice`), a bridge
        // whose parent has exited, and one whose parent cannot be told from a
        // recycled pid.  See `process_info::boot_window_bridges`.
        // A bridge already seen in the tree is not the blind boot state this
        // guard is for, and the attached stage below decides for it; skipping
        // the system wide recency scan keeps this press as cheap as before.
        if !bridge_in_tree && crate::platform::process_info::foreground_fell_back_to_root(child_pid) {
            let recent = crate::platform::process_info::boot_window_bridges(
                crate::platform::process_info::BRIDGE_BOOT_WINDOW,
            );
            if let Some((bridge_pid, age)) = recent.unattributed {
                log(&format!("childless foreground fallback with a just-started system bridge (pid={} bridge={} age={}ms): deliver raw 0x03 only, skip CTRL_C_EVENT", child_pid, bridge_pid, age.as_millis()));
                strip_processed_input(child_pid, &log);
                return CtrlCPress::done();
            }
            match recent.launched {
                Some((bridge_pid, launcher_pid, age)) => log(&format!("childless foreground fallback, the bridge started within {}s (bridge={} age={}ms) was started by live pid {}, not by this pane: CTRL_C_EVENT broadcast allowed (pid={})", crate::platform::process_info::BRIDGE_BOOT_WINDOW.as_secs(), bridge_pid, age.as_millis(), launcher_pid, child_pid)),
                None => log(&format!("childless foreground fallback, no bridge started within {}s: CTRL_C_EVENT broadcast allowed (pid={})", crate::platform::process_info::BRIDGE_BOOT_WINDOW.as_secs(), child_pid)),
            }
        }

        let console_guard = portable_pty::console_state_lock();
        unsafe {
            let had_console = reattach && GetConsoleWindow() != 0;

            log(&format!("called: pid={} reattach={} had_console={}", child_pid, reattach, had_console));

            if !free_and_attach(child_pid, "ctrl_c") {
                if had_console { reattach_parent_console(); }
                return CtrlCPress::done();
            }

            // Issue #579: GenerateConsoleCtrlEvent(_, 0) broadcasts to EVERY
            // process on this console, while the foreground_is_vt_bridge guard
            // above classified only the deepest leaf of one child chain.  A VT
            // bridge the leaf walk missed — a backgrounded `wsl.exe &` job, an
            // interop child below wsl.exe, or a mis-resolved sibling (Windows
            // PIDs are not monotonic, so the highest-PID-child heuristic can
            // descend the wrong subtree) — still dies to the broadcast: either
            // directly (bridge on this console) or through a Cygwin/MSYS shell
            // on this console whose runtime hard-kills its native descendants
            // on CTRL_C_EVENT, even background ones parked on hidden consoles.
            // Now that we are attached, classify the console's REAL membership
            // and skip the signal when the broadcast would hit a bridge.  The
            // raw 0x03 the call site writes still reaches the foreground app,
            // which is all tmux ever delivers.
            let mut console_pids = vec![0u32; 64];
            let mut n = GetConsoleProcessList(console_pids.as_mut_ptr(), console_pids.len() as u32);
            if n as usize > console_pids.len() {
                console_pids.resize(n as usize, 0);
                n = GetConsoleProcessList(console_pids.as_mut_ptr(), console_pids.len() as u32);
            }
            crate::platform::process_info::repin_unless_known(&console_pids[..(n as usize).min(console_pids.len())]);
            {
                let members: Vec<String> = console_pids[..(n as usize).min(console_pids.len())].iter()
                    .map(|p| crate::platform::process_info::classify_console_member(*p))
                    .collect();
                log(&format!("console process list n={} members=[{}]", n, members.join(" | ")));
            }
            if n > 0 && crate::platform::process_info::console_broadcast_hits_bridge(&console_pids[..(n as usize).min(console_pids.len())]) {
                log(&format!("vt bridge on pane console (pid={}): deliver raw 0x03 only, skip CTRL_C_EVENT broadcast", child_pid));
                // Same cooked-mode hazard as the earlier skip paths: make sure
                // the raw 0x03 arrives as input, not as a conhost-side signal
                // — UNLESS a plain native app (ping under Git Bash) is on the
                // console, in which case conhost's conversion IS its interrupt
                // and must stay armed (measured regression).
                if crate::platform::process_info::console_has_plain_native_app(&console_pids[..(n as usize).min(console_pids.len())]) {
                    log("plain native app on pane console: keep PROCESSED_INPUT so its interrupt still fires");
                } else {
                    let conin: [u16; 7] = [
                        'C' as u16, 'O' as u16, 'N' as u16,
                        'I' as u16, 'N' as u16, '$' as u16, 0,
                    ];
                    let h = CreateFileW(
                        conin.as_ptr(),
                        GENERIC_READ | GENERIC_WRITE,
                        FILE_SHARE_READ | FILE_SHARE_WRITE,
                        std::ptr::null(),
                        OPEN_EXISTING,
                        0,
                        std::ptr::null(),
                    );
                    if h != INVALID_HANDLE && h != 0 {
                        let mut mode: u32 = 0;
                        if GetConsoleMode(h as *mut c_void, &mut mode) != 0
                            && mode & ENABLE_PROCESSED_INPUT != 0
                        {
                            SetConsoleMode(h as *mut c_void, mode & !ENABLE_PROCESSED_INPUT);
                            log(&format!("stripped PROCESSED_INPUT (was 0x{:04X}) so the raw 0x03 arrives as input", mode));
                        }
                        CloseHandle(h);
                    }
                }
                detach_console();
                if had_console { reattach_parent_console(); }
                return CtrlCPress::done();
            }

            // Issue #638: the broadcast must be able to REACH the process that
            // justified it.  A non-shell application that hosts its own
            // terminal (Neovim `:terminal`, or anything that calls
            // CreatePseudoConsole for a child) leaves that child a PPID
            // descendant of the pane, so the leaf walk above classifies it and
            // `fg_is_shell` comes back true, while the child actually lives on
            // the host's PRIVATE pseudoconsole and is absent from the list we
            // just enumerated.  Broadcasting then signals everyone who IS on
            // this console, the hosting application included, and never touches
            // the shell we were aiming at.  Measured: `nvim --clean` with
            // `:terminal` at an idle prompt, console = {psmux, nvim, nvim,
            // pwsh} with the inner shell nowhere in it, and nvim dies with
            // `Caught deadly signal 'SIGINT'`.
            //
            // Do instead what tmux does: write the raw 0x03 byte to the pane
            // (the call site does this) and let the hosting application forward
            // it down its own channel.  tmux on Unix cannot signal the process
            // hosting a pty either; it writes the byte and the line discipline
            // signals the foreground group of that pty alone.
            //
            // The console mode is deliberately left alone here, unlike the
            // bridge skips above.  An application that hosts a terminal runs
            // the pane console raw (measured mode 0x0208, PROCESSED_INPUT
            // clear), which is exactly the state in which the byte arrives as
            // an input record; and it is the console's `plain native app`, so
            // the bridge paths would keep PROCESSED_INPUT for it anyway.
            if n > 0 && !crate::platform::process_info::broadcast_can_reach_foreground(
                child_pid,
                fg_leaf_pid,
                &console_pids[..(n as usize).min(console_pids.len())],
            ) {
                log(&format!(
                    "foreground leaf pid={:?} is not on the pane console (root={}): a non-shell app hosts its own terminal, deliver raw 0x03 only, skip CTRL_C_EVENT broadcast",
                    fg_leaf_pid, child_pid
                ));
                detach_console();
                if had_console { reattach_parent_console(); }
                return CtrlCPress::done();
            }

            // Open the console input buffer to check / fix ENABLE_PROCESSED_INPUT
            let conin: [u16; 7] = [
                'C' as u16, 'O' as u16, 'N' as u16,
                'I' as u16, 'N' as u16, '$' as u16, 0,
            ];
            let handle = CreateFileW(
                conin.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null(),
            );

            // If we temporarily flip ENABLE_PROCESSED_INPUT on to make
            // GenerateConsoleCtrlEvent fire, remember the handle + original mode
            // so we can restore the shell's raw console state afterwards.
            //
            // Leaving PROCESSED_INPUT permanently ON corrupts PSReadLine, which
            // deliberately runs the console RAW (PROCESSED_INPUT cleared) so it
            // can read Ctrl+C as a key event and cancel the input line.  Once the
            // flag is stuck on, the raw 0x03 byte the caller writes is swallowed
            // by the console as a no-op CTRL_C_EVENT at a bare prompt instead of
            // reaching PSReadLine as a key, so only the *first* Ctrl+C cancels the
            // line and every subsequent press is silently dropped (repeated-Ctrl+C
            // regression).
            let mut restore_mode: Option<(isize, u32)> = None;

            if handle != INVALID_HANDLE && handle != 0 {
                let mut mode: u32 = 0;
                if GetConsoleMode(handle as *mut c_void, &mut mode) != 0 {
                    log(&format!("console mode=0x{:04X} PROCESSED_INPUT={} fg_is_shell={}", mode, mode & ENABLE_PROCESSED_INPUT != 0, fg_is_shell));
                    match ctrl_c_broadcast_plan(mode, fg_is_shell) {
                        CtrlCPlan::ByteSignals => {
                            // Issue #1156: conhost converts the raw 0x03 the
                            // call site writes into the one CTRL_C_EVENT this
                            // press is worth.  A broadcast here would be the
                            // second SIGINT.
                            //
                            // The byte travels through the ConPTY input pipe,
                            // though, and a press must never be lost on the
                            // way (a pwsh interrupt that never came was seen
                            // about 2 in 300 in busy sweeps).  So stay
                            // attached, keep the console lock, and let the
                            // call site write the byte: `CtrlCPress::byte_written`
                            // then waits for the CTRL_C_EVENT conhost raises
                            // from it (this process is on the console and its
                            // handler counts it) and broadcasts one itself
                            // only when none came.
                            log(&format!("PROCESSED_INPUT already on for pid={}: the raw 0x03 raises the CTRL_C_EVENT, broadcast only if it does not arrive", child_pid));
                            CloseHandle(handle);
                            return CtrlCPress {
                                pending: Some(PendingCtrlC {
                                    _lock: console_guard,
                                    had_console,
                                    child_pid,
                                    seen_before: CTRL_C_SEEN.load(std::sync::atomic::Ordering::SeqCst),
                                }),
                            };
                        }
                        CtrlCPlan::ByteOnly => {
                            // Live raw-mode TUI (Copilot CLI, vim, ...): it
                            // cleared ENABLE_PROCESSED_INPUT to read raw 0x03
                            // itself and decide copy-vs-interrupt.  The call
                            // site writes raw 0x03 to the PTY (just before or
                            // just after this call); firing GenerateConsoleCtrlEvent
                            // would bypass the app and kill it.  Skip the signal
                            // and detach cleanly.  (We have not installed the
                            // ignore-handler yet, so there is nothing to restore.)
                            log(&format!("raw-mode non-shell foreground pid={}: deliver raw 0x03, skip CTRL_C_EVENT", child_pid));
                            CloseHandle(handle);
                            detach_console();
                            if had_console { reattach_parent_console(); }
                            return CtrlCPress::done();
                        }
                        CtrlCPlan::BroadcastRawShell => {
                            // Raw-mode shell prompt (e.g. PSReadLine).  Flip
                            // PROCESSED_INPUT on *only* for the duration of the
                            // signal, then restore the original raw mode below so the
                            // NEXT Ctrl+C is still delivered to the shell as a key
                            // event.  Keep the handle open until the restore.
                            log(&format!("re-enabling ENABLE_PROCESSED_INPUT (temporary) for pid={}", child_pid));
                            SetConsoleMode(handle as *mut c_void, mode | ENABLE_PROCESSED_INPUT);
                            restore_mode = Some((handle, mode));
                        }
                    }
                } else {
                    CloseHandle(handle);
                }
            }

            // Ignore CTRL_C in our own process so GenerateConsoleCtrlEvent
            // doesn't kill psmux (we're temporarily on the child's console).
            // Passing None as handler with add=1 tells the system to ignore
            // Ctrl+C signals in this process.
            SetConsoleCtrlHandler(None, 1);

            let ok = GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0);
            let err = GetLastError();

            log(&format!("GenerateConsoleCtrlEvent => ok={} err={}", ok, err));

            // GenerateConsoleCtrlEvent dispatches asynchronously via a system
            // thread pool.  Sleep while still attached so the signal has time
            // to propagate through the console subsystem before we detach.
            // psmux is protected by the preceding SetConsoleCtrlHandler(None, 1).
            std::thread::sleep(std::time::Duration::from_millis(5));

            // Restore the shell's original (raw) console input mode now that the
            // signal has been delivered.  This is what keeps *repeated* Ctrl+C
            // working: PSReadLine left PROCESSED_INPUT cleared so it could read
            // Ctrl+C as a key, and the next press must still arrive that way.
            // Leaving it cooked makes every Ctrl+C after the first a silent
            // no-op at a bare prompt.
            if let Some((h, orig)) = restore_mode {
                SetConsoleMode(h as *mut c_void, orig);
                CloseHandle(h);
            }

            // Detach from the child's console BEFORE restoring Ctrl+C handling.
            // If we restore the default handler while still attached, the async
            // handler thread might terminate psmux.  Detaching first ensures the
            // event only targets processes that remain on the console.
            detach_console();

            // Restore default Ctrl+C handling now that we're detached
            SetConsoleCtrlHandler(None, 0);

            if had_console {
                reattach_parent_console();
            }

            let _ = ok;
            CtrlCPress::done()
        }
    }

    /// Send a genuine CTRL_BREAK_EVENT to the pane's ConPTY child (issue #454).
    ///
    /// Ctrl+Break exists precisely to stop a program that ignores Ctrl+C, so it
    /// must deliver a REAL break signal — not the Ctrl+C path a program can trap
    /// and swallow.  We briefly FreeConsole()/AttachConsole() onto the child's
    /// hidden ConPTY console and broadcast CTRL_BREAK_EVENT to process group 0,
    /// exactly what a terminal emulator does when the user presses Ctrl+Break.
    ///
    /// This DOES reach the ConPTY child: attaching to the child's console places
    /// us in its process group, and the broadcast reaches every process on it
    /// (proven to kill a Ctrl+C-immune program while the session survives). The
    /// temporarily-attached server survives because its own process-wide console
    /// control handler returns TRUE for CTRL_BREAK_EVENT (see
    /// `install_console_ctrl_handler`).
    ///
    /// Unlike Ctrl+C there is no copy-vs-interrupt negotiation: Ctrl+Break is an
    /// unconditional break in a native console, so we deliver it regardless of
    /// the foreground app's console input mode — its delivery is not gated by
    /// ENABLE_PROCESSED_INPUT.
    pub fn send_ctrl_break_event(child_pid: u32, reattach: bool) -> bool {
        const CTRL_BREAK_EVENT: u32 = 1;

        type HandlerRoutine = unsafe extern "system" fn(u32) -> i32;

        #[link(name = "kernel32")]
        extern "system" {
            fn SetConsoleCtrlHandler(
                handler: Option<HandlerRoutine>,
                add: i32,
            ) -> i32;
            fn GenerateConsoleCtrlEvent(
                ctrl_event: u32,
                process_group_id: u32,
            ) -> i32;
        }

        fn log(msg: &str) {
            debug_log(&format!("ctrl_break: {}", msg));
        }

        // A handler that SURVIVES both Ctrl+C and Ctrl+Break.  We attach to the
        // child's console and broadcast CTRL_BREAK to group 0, which also targets
        // us (the server) since we are momentarily on that console.  Returning
        // TRUE for CTRL_BREAK_EVENT is what keeps the server — and therefore every
        // other session — alive through our own broadcast.  Registered AFTER
        // AttachConsole and torn down immediately after, exactly like a terminal
        // emulator's Ctrl+Break sender.
        unsafe extern "system" fn survive_break(ctrl_type: u32) -> i32 {
            match ctrl_type {
                0 | 1 => 1, // CTRL_C_EVENT | CTRL_BREAK_EVENT -> handled, survive
                _ => 0,
            }
        }

        let _console_guard = portable_pty::console_state_lock();
        unsafe {
            let had_console = reattach && GetConsoleWindow() != 0;

            log(&format!("called: pid={} reattach={} had_console={}", child_pid, reattach, had_console));

            if !free_and_attach(child_pid, "ctrl_break") {
                if had_console { reattach_parent_console(); }
                return false;
            }

            // Install the survive-break handler now that we share the child's
            // console, so the broadcast below cannot terminate the server.
            SetConsoleCtrlHandler(Some(survive_break), 1);

            let ok = GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, 0);
            let err = GetLastError();
            log(&format!("GenerateConsoleCtrlEvent(CTRL_BREAK) => ok={} err={}", ok, err));

            // GenerateConsoleCtrlEvent dispatches asynchronously via a system
            // thread pool.  Sleep while still attached AND still protected so the
            // signal propagates through the console subsystem before we detach.
            std::thread::sleep(std::time::Duration::from_millis(20));

            // Detach from the child's console first, then remove our temporary
            // handler so a late async break can only target processes that remain
            // on the console.  `detach_console` leaves the server its survival
            // handler.
            detach_console();
            SetConsoleCtrlHandler(Some(survive_break), 0);

            if had_console {
                reattach_parent_console();
            }

            ok != 0
        }
    }

    pub fn char_to_vk(ch: char) -> u16 {
        match ch {
            '\x1b' => 0x1B,  // VK_ESCAPE — VkKeyScanW returns -1 for non-printable
            '\r'   => 0x0D,  // VK_RETURN
            _ => {
                #[link(name = "user32")]
                extern "system" {
                    fn VkKeyScanW(ch: u16) -> i16;
                }
                let mut buf = [0u16; 2];
                let wch = ch.to_ascii_lowercase().encode_utf16(&mut buf)[0];
                let result = unsafe { VkKeyScanW(wch) };
                if result == -1 { 0u16 } else { (result & 0xFF) as u16 }
            }
        }
    }

    /// Map a virtual key code to its scan code.
    pub fn vk_to_scan(vk: u16) -> u16 {
        // User32, not kernel32: `MapVirtualKeyW` is documented under User32.lib
        // / User32.dll, and it is not in kernel32.lib. The other declaration of
        // it in this file, in `caret`, already says user32.
        #[link(name = "user32")]
        extern "system" {
            fn MapVirtualKeyW(code: u32, map_type: u32) -> u32;
        }
        // MAPVK_VK_TO_VSC = 0
        unsafe { MapVirtualKeyW(vk as u32, 0) as u16 }
    }

    /// Inject a modified key event into a child process's console input buffer.
    ///
    /// Uses WriteConsoleInputW with the appropriate control_key_state flags
    /// (LEFT_CTRL_PRESSED, LEFT_ALT_PRESSED, SHIFT_PRESSED) matching how
    /// Windows Terminal synthesises input events.
    ///
    /// This is necessary because ConPTY does NOT reassemble ESC+char into
    /// native Alt+key events — PSReadLine and other console apps receive
    /// them as separate key events.  Similarly, Ctrl+Alt+key written as
    /// ESC + control-char is not reassembled.
    ///
    /// For Ctrl+key: `u_char` = control character (ch & 0x1F); for Alt+key:
    /// `u_char` = the plain char; for Ctrl+Alt: `u_char` = control character.
    /// Sends both key-down and key-up events for proper event pairing.
    pub fn send_modified_key_event(child_pid: u32, ch: char, ctrl: bool, alt: bool, shift: bool) -> bool {
        const LEFT_ALT_PRESSED: u32 = 0x0002;
        const LEFT_CTRL_PRESSED: u32 = 0x0008;
        const SHIFT_PRESSED: u32 = 0x0010;

        // Build control_key_state flags (matching Windows Terminal convention)
        let mut flags: u32 = 0;
        if ctrl { flags |= LEFT_CTRL_PRESSED; }
        if alt  { flags |= LEFT_ALT_PRESSED; }
        if shift { flags |= SHIFT_PRESSED; }

        let base_char = if shift && !ctrl { ch.to_ascii_uppercase() } else { ch };
        let u_char_value: u16 = if ctrl {
            (base_char.to_ascii_lowercase() as u16) & 0x1F
        } else {
            let mut buf = [0u16; 2];
            base_char.encode_utf16(&mut buf)[0]
        };

        debug_log(&format!("send_modified_key_event: pid={} char='{}' ctrl={} alt={} shift={}",
            child_pid, ch, ctrl, alt, shift));
        send_key_record(child_pid, char_to_vk(ch), u_char_value, flags)
    }

    /// Write one key press and its release, exactly as given, into the console
    /// input buffer of `child_pid`'s console with WriteConsoleInputW.
    pub fn send_key_record(child_pid: u32, vk: u16, u_char_value: u16, flags: u32) -> bool {
        let _console_guard = portable_pty::console_state_lock();
        unsafe {
            let had_console = GetConsoleWindow() != 0;
            if !free_and_attach(child_pid, "send_key_record") {
                if had_console { reattach_parent_console(); }
                return false;
            }

            let conin: [u16; 7] = [
                'C' as u16, 'O' as u16, 'N' as u16,
                'I' as u16, 'N' as u16, '$' as u16, 0,
            ];
            let handle = CreateFileW(
                conin.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null(),
            );

            if handle == INVALID_HANDLE || handle == 0 {
                debug_log(&format!("send_key_record: CreateFileW(CONIN$) FAILED"));
                detach_console();
                if had_console { reattach_parent_console(); }
                return false;
            }

            const KEY_EVENT: u16 = 0x0001;

            #[repr(C)]
            #[derive(Copy, Clone)]
            struct KEY_EVENT_RECORD {
                key_down: i32,
                repeat_count: u16,
                virtual_key_code: u16,
                virtual_scan_code: u16,
                u_char: u16,
                control_key_state: u32,
            }

            #[repr(C)]
            struct KEY_INPUT_RECORD {
                event_type: u16,
                _padding: u16,
                event: KEY_EVENT_RECORD,
            }

            let scan = vk_to_scan(vk);

            let records = [
                KEY_INPUT_RECORD {
                    event_type: KEY_EVENT,
                    _padding: 0,
                    event: KEY_EVENT_RECORD {
                        key_down: 1,
                        repeat_count: 1,
                        virtual_key_code: vk,
                        virtual_scan_code: scan,
                        u_char: u_char_value,
                        control_key_state: flags,
                    },
                },
                KEY_INPUT_RECORD {
                    event_type: KEY_EVENT,
                    _padding: 0,
                    event: KEY_EVENT_RECORD {
                        key_down: 0,
                        repeat_count: 1,
                        virtual_key_code: vk,
                        virtual_scan_code: scan,
                        u_char: u_char_value,
                        control_key_state: flags,
                    },
                },
            ];

            let mut written: u32 = 0;
            let result = WriteConsoleInputW(
                handle,
                records.as_ptr() as *const INPUT_RECORD,
                2,
                &mut written,
            );

            debug_log(&format!("send_key_record: pid={} vk=0x{:02X} scan=0x{:02X} u_char=0x{:04X} flags=0x{:04X} => ok={} written={}",
                child_pid, vk, scan, u_char_value, flags, result != 0, written));

            CloseHandle(handle);
            detach_console();
            if had_console {
                reattach_parent_console();
            }

            result != 0 && written >= 1
        }
    }

    /// Convenience: inject Alt+key event.
    pub fn send_alt_key_event(child_pid: u32, ch: char) -> bool {
        send_modified_key_event(child_pid, ch, false, true, false)
    }

    /// Inject a modified Enter (VK_RETURN) event via WriteConsoleInputW.
    ///
    /// ConPTY cannot reconstruct Shift+Enter from VT sequences (\x1b\r is
    /// misinterpreted as Alt+Enter).  Native injection delivers the exact
    /// KEY_EVENT_RECORD with the correct modifier flags, so PSReadLine and
    /// other console-API-based readers see the true Shift/Ctrl/Alt+Enter.
    pub fn send_modified_enter_event(child_pid: u32, ctrl: bool, alt: bool, shift: bool) -> bool {
        let _console_guard = portable_pty::console_state_lock();
        unsafe {
            let had_console = GetConsoleWindow() != 0;
            if !free_and_attach(child_pid, "send_modified_enter_event") {
                if had_console { reattach_parent_console(); }
                return false;
            }

            let conin: [u16; 7] = [
                'C' as u16, 'O' as u16, 'N' as u16,
                'I' as u16, 'N' as u16, '$' as u16, 0,
            ];
            let handle = CreateFileW(
                conin.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null(),
            );

            if handle == INVALID_HANDLE || handle == 0 {
                debug_log(&format!("send_modified_enter_event: CreateFileW(CONIN$) FAILED"));
                detach_console();
                if had_console { reattach_parent_console(); }
                return false;
            }

            const KEY_EVENT: u16 = 0x0001;
            const LEFT_ALT_PRESSED: u32 = 0x0002;
            const LEFT_CTRL_PRESSED: u32 = 0x0008;
            const SHIFT_PRESSED: u32 = 0x0010;
            const VK_RETURN: u16 = 0x0D;

            #[repr(C)]
            #[derive(Copy, Clone)]
            struct KEY_EVENT_RECORD {
                key_down: i32,
                repeat_count: u16,
                virtual_key_code: u16,
                virtual_scan_code: u16,
                u_char: u16,
                control_key_state: u32,
            }

            #[repr(C)]
            struct KEY_INPUT_RECORD {
                event_type: u16,
                _padding: u16,
                event: KEY_EVENT_RECORD,
            }

            #[link(name = "user32")]
            extern "system" {
                fn MapVirtualKeyW(code: u32, map_type: u32) -> u32;
            }

            let mut flags: u32 = 0;
            if ctrl  { flags |= LEFT_CTRL_PRESSED; }
            if alt   { flags |= LEFT_ALT_PRESSED; }
            if shift { flags |= SHIFT_PRESSED; }

            // MAPVK_VK_TO_VSC = 0
            let scan = MapVirtualKeyW(VK_RETURN as u32, 0) as u16;

            // Plain Ctrl+Enter carries LF (0x0A) as the character payload, matching
            // Windows Terminal's regular input encoder (TerminalInput::_encodeRegular).
            // The VK_RETURN + LEFT_CTRL metadata is preserved so Console-API readers
            // (PSReadLine) still see Ctrl+Enter, while VT/raw stdin readers (Node/libuv
            // apps like pi, Claude Code) receive LF instead of CR (#409).  Shift/Alt
            // Enter variants keep CR to preserve their existing behavior.
            let u_char = if ctrl && !alt && !shift { '\n' as u16 } else { '\r' as u16 };

            let records = [
                KEY_INPUT_RECORD {
                    event_type: KEY_EVENT,
                    _padding: 0,
                    event: KEY_EVENT_RECORD {
                        key_down: 1,
                        repeat_count: 1,
                        virtual_key_code: VK_RETURN,
                        virtual_scan_code: scan,
                        u_char,
                        control_key_state: flags,
                    },
                },
                KEY_INPUT_RECORD {
                    event_type: KEY_EVENT,
                    _padding: 0,
                    event: KEY_EVENT_RECORD {
                        key_down: 0,
                        repeat_count: 1,
                        virtual_key_code: VK_RETURN,
                        virtual_scan_code: scan,
                        u_char,
                        control_key_state: flags,
                    },
                },
            ];

            let mut written: u32 = 0;
            let result = WriteConsoleInputW(
                handle,
                records.as_ptr() as *const INPUT_RECORD,
                2,
                &mut written,
            );

            debug_log(&format!("send_modified_enter_event: pid={} ctrl={} alt={} shift={} scan=0x{:02X} u_char=0x{:04X} flags=0x{:04X} => ok={} written={}",
                child_pid, ctrl, alt, shift, scan, u_char, flags, result != 0, written));

            CloseHandle(handle);
            detach_console();
            if had_console {
                reattach_parent_console();
            }

            result != 0 && written >= 1
        }
    }
}

#[cfg(not(windows))]
pub mod mouse_inject {
    // Win32 MOUSE_EVENT flag values (winuser.h). The stubs below ignore them,
    // but callers reference the constants directly so they must exist on
    // every platform.
    pub const FROM_LEFT_1ST_BUTTON_PRESSED: u32 = 0x0001;
    pub const RIGHTMOST_BUTTON_PRESSED: u32 = 0x0002;
    pub const FROM_LEFT_2ND_BUTTON_PRESSED: u32 = 0x0004;
    pub const MOUSE_MOVED: u32 = 0x0001;
    pub const MOUSE_WHEELED: u32 = 0x0004;
    pub const MOUSE_HWHEELED: u32 = 0x0008;
    pub fn get_child_pid(_child: &dyn portable_pty::Child) -> Option<u32> { None }
    pub fn send_mouse_event(_pid: u32, _col: i16, _row: i16, _btn: u32, _flags: u32, _reattach: bool) -> bool { false }
    pub fn send_vt_sequence(_pid: u32, _sequence: &[u8]) -> bool { false }
    pub fn query_vti_enabled(_pid: u32) -> Option<bool> { None }
    pub fn ensure_vti_enabled(_pid: u32) -> bool { false }
    pub struct CtrlCPress;
    impl CtrlCPress { pub fn byte_written(self) {} }
    pub fn send_ctrl_c_event(_pid: u32, _reattach: bool) -> CtrlCPress { CtrlCPress }
    pub fn send_ctrl_break_event(_pid: u32, _reattach: bool) -> bool { false }
    pub fn query_mouse_input_enabled(_pid: u32) -> Option<bool> { None }
    pub fn query_console_input_mode(_pid: u32) -> Option<u32> { None }
    pub fn query_console_process_ids(_pid: u32) -> Option<Vec<u32>> { None }
    pub fn send_vt_response(_pid: u32, _text: &str) -> bool { false }
    pub fn inject_paste(_pid: u32, _text: &str, _abort: &std::sync::atomic::AtomicBool) -> crate::pane::PasteInjectResult {
        crate::pane::PasteInjectResult { consumed: 0, complete: false }
    }
    pub fn send_vt_reply(_pid: u32, _text: &str) -> bool { false }
    pub fn log_lost_reply(_pid: Option<u32>, _kind: &str, _len: usize) {}
    pub fn log_query_bound(_pane_id: usize, _bound: usize) {}
    pub fn send_modified_key_event(_pid: u32, _ch: char, _ctrl: bool, _alt: bool, _shift: bool) -> bool { false }
    pub fn send_key_record(_pid: u32, _vk: u16, _u_char: u16, _flags: u32) -> bool { false }
    pub fn send_alt_key_event(_pid: u32, _ch: char) -> bool { false }
    pub fn send_modified_enter_event(_pid: u32, _ctrl: bool, _alt: bool, _shift: bool) -> bool { false }
    pub fn char_to_vk(_ch: char) -> u16 { 0 }
    pub fn vk_to_scan(_vk: u16) -> u16 { 0 }
}

// ---------------------------------------------------------------------------
// Process tree walks that a recycled parent pid cannot fool
// ---------------------------------------------------------------------------

/// The one place psmux follows a Toolhelp `ParentProcessId` link.
///
/// Windows reuses pids, and `ParentProcessId` is a number recorded when the
/// child was created, never updated.  Once the real parent exits, its pid can
/// be handed to an unrelated process, and every survivor that still names the
/// old pid now LOOKS like a child of the newcomer.  A desktop is full of such
/// survivors at any moment: `explorer.exe` (userinit exited), `vctip.exe`
/// (the MSVC linker that started it exited), every orphan of a short lived
/// launcher.  When a pane process is created with one of those recycled pids,
/// a walk that trusts the number adopts the survivor (and its whole subtree)
/// into the pane.  That is how `#{pane_current_command}` named `vctip` for a
/// pane running a completely different program (test_issue657, sweep
/// 2026-10-02), and how a tree kill once walked into session 0 and
/// terminated svchost (the BSOD behind `process_kill::is_protected_image`).
///
/// tmux never has this problem because it asks the kernel: `osdep_get_name`
/// reads the tty's foreground process group (`tcgetpgrp`), which no pid
/// recycling can forge.  Windows has no such answer for a console, so the
/// ordering of creation times is the guard: a genuine child is always created
/// at or after its parent, a survivor of a recycled pid is always older than
/// the newcomer.  Every walk below validates each edge it FOLLOWS (never the
/// whole table) with [`edge_is_genuine`], and gets creation times from an
/// injected source so the walks stay pure and testable.
#[cfg(windows)]
pub(crate) mod proc_tree {
    /// A row of a process table: what a walk needs from it.
    pub(crate) trait ProcRow {
        fn pid(&self) -> u32;
        fn ppid(&self) -> u32;
    }

    /// The kill path's table: `(pid, ppid)`.
    impl ProcRow for (u32, u32) {
        fn pid(&self) -> u32 { self.0 }
        fn ppid(&self) -> u32 { self.1 }
    }

    /// The process_info table: `(pid, ppid, lowercased exe name)`.
    impl ProcRow for (u32, u32, String) {
        fn pid(&self) -> u32 { self.0 }
        fn ppid(&self) -> u32 { self.1 }
    }

    /// Creation time (FILETIME ticks) of a pid, `None` when it cannot be read.
    pub(crate) type CreationOf<'a> = &'a mut dyn FnMut(u32) -> Option<u64>;

    /// A parent to child edge in a Toolhelp snapshot is only trustworthy if
    /// the child was created at or after the parent (see the module doc).
    /// Equal stamps are accepted: process creation times are taken from the
    /// system clock at tick granularity, so a shell and the command it starts
    /// at once routinely share one.  An unknown time on either side is NOT
    /// genuine: a process psmux cannot query is never walked into.  Every pane
    /// descendant runs under the server's own token in the server's own
    /// session, where `PROCESS_QUERY_LIMITED_INFORMATION` succeeds (elevated
    /// same session targets included, measured for #650), so "unknown" in a
    /// pane walk means the process has already exited or is not the pane's.
    pub(crate) fn edge_is_genuine(parent_creation: Option<u64>, child_creation: Option<u64>) -> bool {
        match (parent_creation, child_creation) {
            (Some(parent), Some(child)) => child >= parent,
            _ => false,
        }
    }

    /// Bound on how deep a single chain walk goes.  With every edge validated
    /// a cycle needs equal creation stamps all the way round, but the bound
    /// costs nothing and keeps any table, however malformed, finite.
    pub(crate) const MAX_CHAIN: usize = 64;

    /// The highest pid child of `parent` that `keep` accepts AND whose edge is
    /// genuine.  Highest pid is psmux's long standing "most recently created"
    /// heuristic; candidates are tried in descending pid order and only until
    /// one validates, so a walk pays one creation lookup per level in the
    /// common case, not one per process on the machine.
    pub(crate) fn highest_genuine_child<'r, R: ProcRow>(
        rows: &'r [R],
        parent: u32,
        creation_of: CreationOf<'_>,
        keep: &dyn Fn(&R) -> bool,
    ) -> Option<&'r R> {
        let mut candidates: Vec<&R> = rows
            .iter()
            .filter(|r| r.ppid() == parent && r.pid() != parent && keep(r))
            .collect();
        if candidates.is_empty() {
            return None;
        }
        // An unqueryable parent has no genuine children (see edge_is_genuine);
        // bail before paying for any child lookups.
        let parent_created = creation_of(parent)?;
        candidates.sort_unstable_by_key(|r| std::cmp::Reverse(r.pid()));
        candidates
            .into_iter()
            .find(|r| edge_is_genuine(Some(parent_created), creation_of(r.pid())))
    }

    /// Follow [`highest_genuine_child`] from `root` down to the deepest
    /// descendant.  `None` when the root has no genuine child at all.
    pub(crate) fn deepest_genuine_descendant<'r, R: ProcRow>(
        rows: &'r [R],
        root: u32,
        creation_of: CreationOf<'_>,
        keep: &dyn Fn(&R) -> bool,
    ) -> Option<&'r R> {
        let mut cur = root;
        let mut leaf = None;
        for _ in 0..MAX_CHAIN {
            match highest_genuine_child(rows, cur, &mut *creation_of, keep) {
                Some(r) => {
                    cur = r.pid();
                    leaf = Some(r);
                }
                None => break,
            }
        }
        leaf
    }

    /// Breadth first walk of `root`'s genuine descendants.  `visit` sees each
    /// accepted row as it is discovered and returns `true` to stop the walk.
    /// Returns the pids discovered, in discovery order.
    pub(crate) fn genuine_descendants<R: ProcRow>(
        rows: &[R],
        root: u32,
        creation_of: CreationOf<'_>,
        visit: &mut dyn FnMut(&R) -> bool,
    ) -> Vec<u32> {
        let mut descendants = Vec::new();
        let mut queue: Vec<u32> = vec![root];
        let mut head = 0;
        while head < queue.len() {
            let parent = queue[head];
            head += 1;
            for r in rows {
                let pid = r.pid();
                if r.ppid() == parent && pid != root && !queue.contains(&pid)
                    && edge_is_genuine(creation_of(parent), creation_of(pid))
                {
                    queue.push(pid);
                    descendants.push(pid);
                    if visit(r) {
                        return descendants;
                    }
                }
            }
        }
        descendants
    }

    /// Is `pid` a genuine descendant of `root`?  Walks UP from `pid`, so the
    /// cost is the depth of `pid`, and every step validates the edge it climbs.
    /// `pid == root` is not answered here (a pid is not its own descendant).
    pub(crate) fn is_genuine_descendant<R: ProcRow>(
        rows: &[R],
        root: u32,
        pid: u32,
        creation_of: CreationOf<'_>,
    ) -> bool {
        let mut cur = pid;
        for _ in 0..MAX_CHAIN {
            let Some(row) = rows.iter().find(|r| r.pid() == cur) else {
                return false;
            };
            let ppid = row.ppid();
            if ppid == 0 || ppid == cur {
                return false;
            }
            if !edge_is_genuine(creation_of(ppid), creation_of(cur)) {
                return false;
            }
            if ppid == root {
                return true;
            }
            cur = ppid;
        }
        false
    }
}

// ---------------------------------------------------------------------------
// Process tree killing — ensures all descendant processes are terminated
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub mod process_kill {
    const TH32CS_SNAPPROCESS: u32 = 0x00000002;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
    const INVALID_HANDLE: isize = -1;

    #[repr(C)]
    struct PROCESSENTRY32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[allow(non_snake_case)]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FILETIME {
        dwLowDateTime: u32,
        dwHighDateTime: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> isize;
        fn Process32FirstW(h_snapshot: isize, lppe: *mut PROCESSENTRY32W) -> i32;
        fn Process32NextW(h_snapshot: isize, lppe: *mut PROCESSENTRY32W) -> i32;
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> isize;
        fn TerminateProcess(h_process: isize, exit_code: u32) -> i32;
        fn CloseHandle(handle: isize) -> i32;
        fn GetProcessTimes(
            h_process: isize,
            lp_creation: *mut FILETIME,
            lp_exit: *mut FILETIME,
            lp_kernel: *mut FILETIME,
            lp_user: *mut FILETIME,
        ) -> i32;
        fn GetSystemTimeAsFileTime(lp: *mut FILETIME);
    }

    #[inline]
    fn filetime_to_u64(ft: FILETIME) -> u64 {
        ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
    }

    /// Current system time as a 64-bit FILETIME (100ns ticks since 1601).
    /// Used as the "cutoff" for PID-reuse detection: any process whose
    /// creation time is LATER than the cutoff captured just before our
    /// snapshot cannot be a process we enumerated, so it must be a reused PID.
    fn now_filetime() -> u64 {
        unsafe {
            let mut ft = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            GetSystemTimeAsFileTime(&mut ft);
            filetime_to_u64(ft)
        }
    }

    /// Read a process's creation time (FILETIME) by PID. Returns None if the
    /// process cannot be opened or queried (already gone, or a different
    /// security context). The handle is opened with QUERY_LIMITED_INFORMATION
    /// which succeeds for same-user processes.
    fn process_creation_filetime(pid: u32) -> Option<u64> {
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h == 0 || h == INVALID_HANDLE {
                return None;
            }
            let mut creation = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let mut exit = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let mut kernel = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let mut user = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let ok = GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user);
            CloseHandle(h);
            if ok == 0 {
                return None;
            }
            Some(filetime_to_u64(creation))
        }
    }

    /// Collect all descendant PIDs of `root_pid` (children, grandchildren, etc.).
    /// Uses a breadth-first traversal of the process tree snapshot.
    ///
    /// Every edge is validated against process creation time before being
    /// followed (`proc_tree::genuine_descendants`): a stale ParentProcessId
    /// link (the parent PID has been reused by an unrelated process since the
    /// real parent exited) is not traversed, which is what keeps this BFS
    /// from walking out of the pane's process tree into the OS process
    /// hierarchy.
    fn collect_descendants(root_pid: u32) -> Vec<u32> {
        collect_descendants_from_table(&snapshot_process_table(), root_pid)
    }

    /// Every genuine descendant of `root_pid`, for callers that act on a
    /// pane's whole tree without killing it (`platform::foreground_shell_tree`).
    pub fn descendant_pids(root_pid: u32) -> Vec<u32> {
        collect_descendants(root_pid)
    }

    /// Executable base names (no extension, lowercase) that must never be
    /// force-killed by psmux under any circumstances. Every name on this list
    /// is a Windows critical-process image: `TerminateProcess`-ing any of
    /// them triggers bugcheck 0xEF `CRITICAL_PROCESS_DIED` and reboots the
    /// whole machine, not just the target process.
    pub(crate) fn is_protected_image(name: &str) -> bool {
        const PROTECTED: &[&str] = &[
            "csrss", "smss", "wininit", "winlogon", "services", "lsass",
            "lsaiso", "svchost", "dwm", "fontdrvhost",
        ];
        let lower = name.to_ascii_lowercase();
        let stripped = lower.strip_suffix(".exe").unwrap_or(&lower);
        PROTECTED.contains(&stripped)
    }

    /// The creation time ordering guard every tree walk shares; it lives in
    /// `platform::proc_tree` with the walks themselves.  Re-exported here
    /// because the kill path is where it was born (the BSOD) and its tests
    /// reach it as `process_kill::edge_is_genuine`.
    pub(crate) use super::proc_tree::edge_is_genuine;

    #[link(name = "kernel32")]
    extern "system" {
        fn ProcessIdToSessionId(dw_process_id: u32, p_session_id: *mut u32) -> i32;
    }

    /// Terminal Services session ID that owns `pid`, or `None` if it cannot be
    /// determined (pid 0, already-exited process, or the API call fails).
    fn process_session_id(pid: u32) -> Option<u32> {
        if pid == 0 {
            return None;
        }
        unsafe {
            let mut session_id: u32 = 0;
            let ok = ProcessIdToSessionId(pid, &mut session_id);
            if ok == 0 {
                return None;
            }
            Some(session_id)
        }
    }

    /// Fail-safe refuse-to-kill verdict for a PID reached via process-tree
    /// traversal. Polarity is deliberately "unknown means protected": every
    /// pane descendant psmux legitimately tears down is a same-user child
    /// process, and `get_process_name`/`process_session_id` both use
    /// `PROCESS_QUERY_LIMITED_INFORMATION`, which succeeds for same-user
    /// processes regardless of elevation — so a genuine pane descendant is
    /// always queryable and this gate never blocks legitimate teardown. Only
    /// a misidentified target (recycled PID pointing at a system process, or
    /// an identity we can't confirm) trips it.
    pub fn is_protected_system_process(pid: u32) -> bool {
        if pid == 0 || pid == 4 {
            return true;
        }
        // Handle-only on purpose: `process_info::get_process_name_or_snapshot`
        // exists for liveness questions (#650) and must not be used here. This
        // gate refuses to kill what it cannot identify, so answering from the
        // snapshot for a PID psmux cannot open would turn "protected" into
        // "killable" for exactly the targets the guard was added for.
        match super::process_info::get_process_name(pid) {
            None => return true,
            Some(name) => {
                if is_protected_image(&name.to_ascii_lowercase()) {
                    return true;
                }
            }
        }
        let target_session = process_session_id(pid);
        let our_session = process_session_id(std::process::id());
        match (target_session, our_session) {
            (Some(t), Some(o)) if t == o => false,
            _ => true,
        }
    }

    /// Force-terminate a single process by PID, guarded against PID reuse by
    /// process creation time (issue #447).
    ///
    /// `max_creation_ft` is `Some(cutoff)` for callers that identified `pid` from
    /// a process snapshot: they capture the cutoff (via `now_filetime()`)
    /// immediately BEFORE snapshotting, so any legitimately enumerated process
    /// was created at or before it. A pid since reused by an unrelated process
    /// was created AFTER the cutoff, so its creation time exceeds it and we refuse
    /// to kill; a pid we cannot query is skipped too (fail safe).
    ///
    /// `None` is for callers that have already settled identity another way — an
    /// exact creation-time match (kill-server's `confirms_identity`) or a
    /// first-class child handle — so no snapshot cutoff applies.
    fn terminate_pid(pid: u32, max_creation_ft: Option<u64>) {
        // PID-reuse guard: verify identity by creation time before killing.
        if let Some(cutoff) = max_creation_ft {
            match process_creation_filetime(pid) {
                // Created after our snapshot cutoff -> PID was reused. Do NOT kill.
                Some(created) if created > cutoff => return,
                // Could not confirm identity (gone / foreign context). Skip to
                // stay on the safe side of the false-kill race.
                None => return,
                _ => {}
            }
        }
        // Fail-safe protection gate: a stale/recycled parent-child edge in the
        // Toolhelp32 BFS (see `edge_is_genuine`) can walk traversal out of the
        // pane's process tree and into the OS process hierarchy (session-0
        // svchost.exe and friends). Terminating one of those triggers bugcheck
        // 0xEF CRITICAL_PROCESS_DIED and reboots the machine, so this check
        // runs on every terminate_pid call regardless of caller.
        if is_protected_system_process(pid) {
            if crate::debug_log::session_log_enabled() {
                crate::debug_log::session_log("process_kill", &format!(
                    "refused to terminate pid {} (protected system process guard)", pid));
            }
            return;
        }
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_INFORMATION, 0, pid);
            if h != 0 && h != INVALID_HANDLE {
                let _ = TerminateProcess(h, 1);
                CloseHandle(h);
            }
        }
    }

    /// Look up the parent process ID of the calling process via the snapshot
    /// table.  Returns None if the snapshot fails or the current PID isn't
    /// found (extremely unlikely).  Used by `detach-client -P` (issue #275).
    pub fn current_parent_pid() -> Option<u32> {
        unsafe {
            let cur_pid = GetCurrentProcessId();
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE || snap == 0 { return None; }
            let mut pe: PROCESSENTRY32W = std::mem::zeroed();
            pe.dw_size = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut found: Option<u32> = None;
            if Process32FirstW(snap, &mut pe) != 0 {
                if pe.th32_process_id == cur_pid {
                    found = Some(pe.th32_parent_process_id);
                }
                while found.is_none() && Process32NextW(snap, &mut pe) != 0 {
                    if pe.th32_process_id == cur_pid {
                        found = Some(pe.th32_parent_process_id);
                    }
                }
            }
            CloseHandle(snap);
            found
        }
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
    }

    /// Forcefully terminate the calling process's parent.  Used to implement
    /// `detach-client -P` parity with tmux (which sends SIGHUP to the parent
    /// shell on POSIX).  Returns true if the parent was located and a
    /// termination request was issued.
    pub fn kill_parent_process() -> bool {
        if let Some(ppid) = current_parent_pid() {
            // Sanity check: don't terminate PID 0 / 4 (System / kernel).
            if ppid == 0 || ppid == 4 { return false; }
            // The recorded parent may have exited and its pid been handed to
            // an unrelated process since (the same stale edge every tree walk
            // guards against, see `proc_tree`).  Only a process created no
            // later than this one can be the parent that started it.
            if !edge_is_genuine(
                process_creation_filetime(ppid),
                process_creation_filetime(std::process::id()),
            ) {
                return false;
            }
            // detach-client -P intentionally targets the caller's own parent
            // shell; there is no snapshot cutoff to verify against, so kill
            // unconditionally.
            terminate_pid(ppid, None);
            true
        } else {
            false
        }
    }

    /// Kill an entire process tree: all descendants first (leaves → root order),
    /// then the root process itself.  Calls `child.kill()` via portable_pty as a
    /// fallback.  Does NOT call `child.wait()` so `try_wait()` still works for
    /// the reaper (`prune_exited`), which will detect the dead process and clean
    /// up the tree node.
    ///
    /// This mirrors how tmux on Linux sends SIGKILL to the pane's process group.
    pub fn kill_process_tree(child: &mut Box<dyn portable_pty::Child>) {
        // Try to get the PID
        let pid = super::mouse_inject::get_child_pid(child.as_ref());

        if let Some(root_pid) = pid {
            // root is still alive here (we just read its PID from the live child
            // handle), so its creation time is <= this cutoff. Used to guard the
            // root PID-kill below against reuse.
            let entry_cutoff = now_filetime();
            // Sweep descendants leaf-first. We run the sweep TWICE: the second
            // pass (a fresh snapshot) catches children the tree spawned AFTER
            // the first snapshot but before we tore it down (issue #447 race #2
            // "missed children"). Each pass captures its own creation-time
            // cutoff BEFORE snapshotting so the PID-reuse guard in terminate_pid
            // rejects any PID reused by a process created after that snapshot.
            for _ in 0..2 {
                let cutoff = now_filetime();
                let mut descs = collect_descendants(root_pid);
                if descs.is_empty() {
                    break;
                }
                descs.reverse();
                for &dpid in &descs {
                    terminate_pid(dpid, Some(cutoff));
                }
            }
            // Kill the root process last. Its PID also gets the reuse guard,
            // gated on the entry cutoff captured while root was still alive.
            terminate_pid(root_pid, Some(entry_cutoff));
        }

        // Fallback: tell portable_pty to kill the direct child process.
        // Do NOT call child.wait() here — the reaper (prune_exited) needs
        // try_wait() to detect the dead process and remove the tree node.
        let _ = child.kill();
    }

    /// Kill a process tree given only its root PID, with the same PID-reuse
    /// guard as [`kill_process_tree`].
    ///
    /// Needed by the warm pool's teardown reaper (#686): a spare whose spawn is
    /// still in flight has no `Child` handle on the server side yet, only the
    /// pid its `CreateProcessW` returned. The cutoff is captured BEFORE the
    /// snapshot, so a pid recycled after this call began is rejected rather
    /// than killed.
    pub fn kill_pid_tree(root_pid: u32) {
        if root_pid == 0 || root_pid == 4 {
            return;
        }
        let cutoff = now_filetime();
        let mut descs = collect_descendants(root_pid);
        descs.reverse();
        for &dpid in &descs {
            terminate_pid(dpid, Some(cutoff));
        }
        terminate_pid(root_pid, Some(cutoff));
    }

    /// Kill multiple process trees using a SINGLE process snapshot.
    /// Much faster than calling `kill_process_tree` N times when
    /// killing an entire session (avoids N separate system snapshots).
    pub fn kill_process_trees_batch(children: &mut [&mut Box<dyn portable_pty::Child>]) {
        // Collect all root PIDs
        let root_pids: Vec<Option<u32>> = children.iter()
            .map(|c| super::mouse_inject::get_child_pid(c.as_ref()))
            .collect();

        // Capture the reuse-guard cutoff BEFORE taking the snapshot: every PID
        // enumerated below was created at or before this instant, so any PID
        // reused by a process created afterwards is rejected by terminate_pid
        // (issue #447 PID-reuse guard).
        let cutoff = now_filetime();

        // Take ONE process snapshot for all trees
        let entries = snapshot_process_table();

        // For each root PID, find descendants using the shared snapshot
        for (i, root_pid_opt) in root_pids.iter().enumerate() {
            if let Some(root_pid) = root_pid_opt {
                let mut descs = collect_descendants_from_table(&entries, *root_pid);
                descs.reverse();
                for &dpid in &descs {
                    terminate_pid(dpid, Some(cutoff));
                }
                terminate_pid(*root_pid, Some(cutoff));
            }
            let _ = children[i].kill();
        }
    }

    /// Take a system-wide process snapshot and return the process table.
    fn snapshot_process_table() -> Vec<(u32, u32)> {
        let mut entries: Vec<(u32, u32)> = Vec::with_capacity(256);
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE || snap == 0 { return entries; }

            let mut pe: PROCESSENTRY32W = std::mem::zeroed();
            pe.dw_size = std::mem::size_of::<PROCESSENTRY32W>() as u32;

            if Process32FirstW(snap, &mut pe) != 0 {
                entries.push((pe.th32_process_id, pe.th32_parent_process_id));
                while Process32NextW(snap, &mut pe) != 0 {
                    entries.push((pe.th32_process_id, pe.th32_parent_process_id));
                }
            }
            CloseHandle(snap);
        }
        entries
    }

    /// BFS from root_pid using a pre-built process table. Same edge-validation
    /// rule as `collect_descendants`: a parent→child edge is only followed if
    /// `edge_is_genuine` confirms the child's creation time is not older than
    /// the parent's, which rejects stale ParentProcessId links from PID reuse.
    fn collect_descendants_from_table(entries: &[(u32, u32)], root_pid: u32) -> Vec<u32> {
        let mut creation_cache: std::collections::HashMap<u32, Option<u64>> =
            std::collections::HashMap::new();
        let mut creation_of = |pid: u32| -> Option<u64> {
            *creation_cache.entry(pid).or_insert_with(|| process_creation_filetime(pid))
        };
        collect_descendants_from_table_with(entries, root_pid, &mut creation_of)
    }

    /// Core of `collect_descendants_from_table` with the creation-time source
    /// injected, so tests can model PID reuse and snapshot timing with fully
    /// synthetic process tables (live-process lookups would return None for
    /// synthetic PIDs and the edge guard would reject every edge).
    fn collect_descendants_from_table_with(
        entries: &[(u32, u32)],
        root_pid: u32,
        creation_of: &mut dyn FnMut(u32) -> Option<u64>,
    ) -> Vec<u32> {
        super::proc_tree::genuine_descendants(entries, root_pid, creation_of, &mut |_| false)
    }

    // ── Orphaned-server reaper support (issue #448) ───────────────────────
    //
    // The stale-port cleanup only removes registry *files* for servers proven
    // dead; a live server whose registry entry was lost (a spawn-race duplicate,
    // or a crashed client's headless server) keeps running forever, invisible to
    // that file-driven pass. These helpers let the reaper enumerate live psmux
    // server processes by identity (loopback TCP listener + image name + creation
    // time) so an untracked one can be terminated at startup.

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetExtendedTcpTable(
            p_tcp_table: *mut u8,
            pdw_size: *mut u32,
            b_order: i32,
            ul_af: u32,
            table_class: u32,
            reserved: u32,
        ) -> u32;
    }

    const AF_INET: u32 = 2;
    const TCP_TABLE_OWNER_PID_LISTENER: u32 = 3;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    /// 127.0.0.1 as a native-endian u32 (bytes 127,0,0,1 in the on-wire order the
    /// TCP table stores dwLocalAddr in). psmux servers always bind 127.0.0.1, so
    /// this is the only address we consider a server listener.
    const LOOPBACK_ADDR: u32 = 0x0100_007F;

    /// Enumerate every 127.0.0.1 TCP *listener* as `(owning_pid, port)`.
    ///
    /// Uses `GetExtendedTcpTable(TCP_TABLE_OWNER_PID_LISTENER)` so only listening
    /// sockets are returned — a psmux *client* never listens, so clients can never
    /// appear here and are structurally safe from the reaper.
    pub fn loopback_listener_pids() -> Vec<(u32, u16)> {
        loopback_tcp_rows(TCP_TABLE_OWNER_PID_LISTENER)
            .into_iter()
            .map(|r| (r.pid, r.local_port))
            .collect()
    }

    const TCP_TABLE_OWNER_PID_CONNECTIONS: u32 = 4;

    /// One IPv4 TCP table row whose local address is 127.0.0.1.
    struct LoopbackTcpRow { state: u32, local_port: u16, remote_port: u16, pid: u32 }

    fn loopback_tcp_rows(table_class: u32) -> Vec<LoopbackTcpRow> {
        let mut out = Vec::new();
        unsafe {
            let mut size: u32 = 0;
            // First call sizes the buffer.
            let _ = GetExtendedTcpTable(
                std::ptr::null_mut(), &mut size, 0, AF_INET, table_class, 0,
            );
            if size == 0 { return out; }
            let mut buf = vec![0u8; size as usize];
            let mut attempts = 0;
            let mut ret = GetExtendedTcpTable(
                buf.as_mut_ptr(), &mut size, 0, AF_INET, table_class, 0,
            );
            // The table can grow between the sizing and filling calls; retry a
            // couple of times on ERROR_INSUFFICIENT_BUFFER with the new size.
            while ret == ERROR_INSUFFICIENT_BUFFER && attempts < 3 {
                buf.resize(size as usize, 0);
                ret = GetExtendedTcpTable(
                    buf.as_mut_ptr(), &mut size, 0, AF_INET, table_class, 0,
                );
                attempts += 1;
            }
            if ret != 0 { return out; }

            // MIB_TCPTABLE_OWNER_PID: u32 dwNumEntries, then rows.
            // MIB_TCPROW_OWNER_PID (24 bytes): state, localAddr, localPort,
            // remoteAddr, remotePort, owningPid — each a u32.
            let base = buf.as_ptr();
            let num = (base as *const u32).read_unaligned() as usize;
            const ROW: usize = 24;
            // dwLocalPort / dwRemotePort are network byte order in the low 16 bits.
            let port_of = |raw: u32| (((raw & 0xff) << 8) | ((raw >> 8) & 0xff)) as u16;
            for i in 0..num {
                let row = base.add(4 + i * ROW);
                if 4 + i * ROW + ROW > buf.len() { break; }
                let local_addr = (row.add(4) as *const u32).read_unaligned();
                if local_addr != LOOPBACK_ADDR { continue; }
                out.push(LoopbackTcpRow {
                    state: (row as *const u32).read_unaligned(),
                    local_port: port_of((row.add(8) as *const u32).read_unaligned()),
                    remote_port: port_of((row.add(16) as *const u32).read_unaligned()),
                    pid: (row.add(20) as *const u32).read_unaligned(),
                });
            }
        }
        out
    }

    /// The process that owns the CLIENT end of a loopback connection: the row
    /// whose local port is the peer's port and whose remote port is ours.
    ///
    /// This is how a server learns `#{client_pid}` (issue #724). It needs
    /// nothing from the client, so it is right for every kind of client (a TUI
    /// attach, `attach -r`, `-CC`) and for a client built before the field
    /// existed.
    pub fn loopback_peer_pid(peer_port: u16, our_port: u16) -> Option<u32> {
        loopback_tcp_rows(TCP_TABLE_OWNER_PID_CONNECTIONS)
            .into_iter()
            .find(|r| r.local_port == peer_port && r.remote_port == our_port && r.pid != 0)
            .map(|r| r.pid)
    }

    /// Whether the SERVER end of our loopback connection has closed: the row
    /// whose local port is the server's and whose remote port is ours is gone,
    /// or is in a closing state (MIB_TCP_STATE: FIN_WAIT1 6, FIN_WAIT2 7,
    /// CLOSING 9, LAST_ACK 10, TIME_WAIT 11, CLOSED 1, DELETE_TCB 12).
    ///
    /// A client waiting for EOF asks this when its read has been idle for a
    /// while. On an ordinary machine the server's FIN reaches the client at
    /// once, so the read ends first and this is never decisive. Some loopback
    /// stream filters swallow that FIN: the server is done and gone while the
    /// client sits ESTABLISHED for ever. The kernel's own table is the one
    /// witness the filter cannot hide.
    pub fn loopback_server_end_closed(server_port: u16, our_port: u16) -> bool {
        const CLOSED: u32 = 1;
        const FIN_WAIT1: u32 = 6;
        const FIN_WAIT2: u32 = 7;
        const CLOSING: u32 = 9;
        const LAST_ACK: u32 = 10;
        const TIME_WAIT: u32 = 11;
        const DELETE_TCB: u32 = 12;
        match loopback_tcp_rows(TCP_TABLE_OWNER_PID_CONNECTIONS)
            .into_iter()
            .find(|r| r.local_port == server_port && r.remote_port == our_port)
        {
            None => true,
            Some(r) => matches!(r.state, CLOSED | FIN_WAIT1 | FIN_WAIT2 | CLOSING | LAST_ACK | TIME_WAIT | DELETE_TCB),
        }
    }

    /// Current system time as a FILETIME (100ns ticks). Callers capture this
    /// BEFORE enumerating processes and pass it to `terminate_server_pid` as the
    /// PID-reuse cutoff (see `terminate_pid`).
    pub fn now_process_filetime() -> u64 {
        now_filetime()
    }

    /// Creation time (FILETIME) of a process by PID, or None if it can't be read.
    pub fn process_creation_time(pid: u32) -> Option<u64> {
        process_creation_filetime(pid)
    }

    /// Terminate a psmux server PID, guarded against PID reuse by process
    /// creation time (issue #447). Pass `Some(cutoff)` (the reaper's path) to
    /// reject a pid reused by a process created after the snapshot that found it;
    /// pass `None` when the caller has already matched creation time exactly
    /// (kill-server's `confirms_identity` against the stored `.pid` value), which
    /// settles identity and makes the cutoff heuristic redundant.
    pub fn terminate_server_pid(pid: u32, max_creation_ft: Option<u64>) {
        terminate_pid(pid, max_creation_ft);
    }

    #[cfg(test)]
    #[path = "../../../tests-rs/test_issue447_kill_pid_reuse.rs"]
    mod tests_issue447_kill_pid_reuse;

    #[cfg(test)]
    #[path = "../../../tests-rs/test_bsod_kill_guard.rs"]
    mod tests_bsod_kill_guard;
}

#[cfg(not(windows))]
pub mod process_kill {
    /// On non-Windows, fall back to simple kill (no wait — let the reaper handle it).
    pub fn kill_process_tree(child: &mut Box<dyn portable_pty::Child>) {
        let _ = child.kill();
    }

    /// Kill by root pid — no-op off Windows (see the Windows twin, #686).
    pub fn kill_pid_tree(_root_pid: u32) {}

    pub fn descendant_pids(_root_pid: u32) -> Vec<u32> {
        Vec::new()
    }

    /// Batch kill — on non-Windows, just kill each child individually.
    pub fn kill_process_trees_batch(children: &mut [&mut Box<dyn portable_pty::Child>]) {
        for child in children.iter_mut() {
            let _ = child.kill();
        }
    }

    // Orphaned-server reaper stubs (issue #448) — no-ops off Windows.
    pub fn loopback_listener_pids() -> Vec<(u32, u16)> { Vec::new() }
    pub fn loopback_peer_pid(_peer_port: u16, _our_port: u16) -> Option<u32> { None }
    pub fn loopback_server_end_closed(_server_port: u16, _our_port: u16) -> bool { false }
    pub fn now_process_filetime() -> u64 { 0 }
    pub fn process_creation_time(_pid: u32) -> Option<u64> { None }
    pub fn terminate_server_pid(_pid: u32, _max_creation_ft: Option<u64>) {}
}

// ---------------------------------------------------------------------------
// Process info queries — get CWD and process name from PID (for format vars)
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub mod process_info {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
    const PROCESS_VM_READ: u32 = 0x0010;
    const MAX_PATH: usize = 260;
    const TH32CS_SNAPPROCESS: u32 = 0x00000002;
    const INVALID_HANDLE: isize = -1;

    #[allow(non_snake_case)]
    #[repr(C)]
    struct PROCESS_BASIC_INFORMATION {
        Reserved1: isize,
        PebBaseAddress: isize, // pointer to PEB
        Reserved2: [isize; 2],
        UniqueProcessId: isize,
        Reserved3: isize,
    }

    #[allow(non_snake_case)]
    #[repr(C)]
    struct UNICODE_STRING {
        Length: u16,
        MaximumLength: u16,
        Buffer: isize, // pointer to wide string
    }

    #[allow(non_snake_case)]
    #[repr(C)]
    struct UNICODE_STRING32 {
        Length: u16,
        MaximumLength: u16,
        Buffer: u32,
    }

    #[repr(C)]
    struct PROCESSENTRY32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> isize;
        fn CloseHandle(handle: isize) -> i32;
        fn QueryFullProcessImageNameW(h: isize, flags: u32, name: *mut u16, size: *mut u32) -> i32;
        fn ReadProcessMemory(
            h_process: isize,
            base_address: isize,
            buffer: *mut u8,
            size: usize,
            bytes_read: *mut usize,
        ) -> i32;
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> isize;
        fn Process32FirstW(h_snapshot: isize, lppe: *mut PROCESSENTRY32W) -> i32;
        fn Process32NextW(h_snapshot: isize, lppe: *mut PROCESSENTRY32W) -> i32;
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryInformationProcess(
            process_handle: isize,
            process_information_class: u32,
            process_information: *mut u8,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    /// Get the executable name of a process by PID (e.g. "pwsh" or "vim").
    pub fn get_process_name(pid: u32) -> Option<String> {
        process_name_by_handle(pid).ok()
    }

    /// `GetLastError` from `OpenProcess` for a PID that names no process at
    /// all (ERROR_INVALID_PARAMETER). A PID the caller is merely refused
    /// reports ERROR_ACCESS_DENIED (5) instead.
    const ERROR_INVALID_PARAMETER: u32 = 87;

    /// [`get_process_name`] that also says why it failed: `Err` carries
    /// `GetLastError` when `OpenProcess` itself failed, or 0 when the handle
    /// opened but the image name could not be read.
    ///
    /// A process that has exited but whose process object is still held open
    /// by someone else (antivirus inspecting a process that just ended is the
    /// usual one) opens fine and then fails the image name query. It is gone
    /// all the same, so it reports ERROR_INVALID_PARAMETER like a PID with no
    /// object at all, which [`name_or_snapshot`] answers without a walk.
    fn process_name_by_handle(pid: u32) -> Result<String, u32> {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetLastError() -> u32;
            fn GetExitCodeProcess(h_process: isize, lp_exit_code: *mut u32) -> i32;
        }
        const STILL_ACTIVE: u32 = 259;
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h == 0 || h == -1 { return Err(GetLastError()); }
            let mut buf = [0u16; 1024];
            let mut size = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut size);
            if ok == 0 {
                let mut code = STILL_ACTIVE;
                let exited = GetExitCodeProcess(h, &mut code) != 0 && code != STILL_ACTIVE;
                CloseHandle(h);
                return Err(if exited { ERROR_INVALID_PARAMETER } else { 0 });
            }
            CloseHandle(h);
            let full_path = OsString::from_wide(&buf[..size as usize])
                .to_string_lossy()
                .into_owned();
            std::path::Path::new(&full_path)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .ok_or(0)
        }
    }

    /// The decision half of [`get_process_name_or_snapshot`], with the
    /// snapshot injected so a test can drive the #650 refusal.
    ///
    /// Only "no such process" skips the snapshot. ERROR_INVALID_PARAMETER is
    /// what `OpenProcess` reports for a PID that is not in the process table,
    /// and the table has nothing to add for it: the only thing a walk could
    /// find there afterwards is a new process that reused the PID, which is
    /// not the one asked about. Every other failure, ERROR_ACCESS_DENIED from
    /// another Terminal Services session first among them, still asks the
    /// table, exactly as before.
    pub(crate) fn name_or_snapshot<S>(by_handle: Result<String, u32>, snapshot: S) -> Option<String>
    where
        S: FnOnce() -> Option<String>,
    {
        match by_handle {
            Ok(name) => Some(name),
            Err(ERROR_INVALID_PARAMETER) => None,
            Err(_) => snapshot(),
        }
    }

    /// Executable name of `pid` for callers asking "is this process still
    /// alive", where an unopenable PID must NOT be read as a dead one.
    ///
    /// `get_process_name` needs a per-process handle, and
    /// `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` is not the universal
    /// same-user privilege the old `pid_anchor_verdict` comment assumed. A
    /// server started from an OpenSSH logon lives in Terminal Services session
    /// 0 under the elevated token sshd mints for an administrator; a desktop
    /// shell lives in session 1 under the UAC-filtered Medium token. Measured
    /// on Windows 11 10.0.26200, same user in every row:
    ///
    /// | caller                    | target                   | QLI handle   |
    /// |---------------------------|--------------------------|--------------|
    /// | session 1, Medium token   | session 0 (sshd spawned) | ERROR 5      |
    /// | session 1, elevated token | session 0 (sshd spawned) | succeeds     |
    /// | session 0                 | session 1                | succeeds     |
    /// | session 1, Medium token   | session 1, elevated      | succeeds     |
    ///
    /// So the refusal needs BOTH halves, a target in another Terminal Services
    /// session and a caller that is not elevated, which is why it only ever bit
    /// the desktop side and why a purely local high-versus-medium pair does not
    /// reproduce it. Reading that one-way refusal as "no such process" made
    /// every desktop invocation, `psmux -V` included, delete a live server's
    /// registry files (issue #650).
    ///
    /// `CreateToolhelp32Snapshot` needs no handle and answers for exactly the
    /// PIDs `OpenProcess` refuses, so it is the right second opinion. It only
    /// runs on the failure path, so the common case pays nothing, and a PID
    /// that is genuinely absent from the table still yields `None` — the fast
    /// reap from issue #448 keeps working.
    ///
    /// This is deliberately a separate entry point rather than a fallback
    /// inside `get_process_name`. The kill guard
    /// (`process_kill::is_protected_system_process`) and the orphan reaper's
    /// candidate filter both read an unopenable PID as "do not touch", and
    /// teaching them to name a process they cannot open would make psmux MORE
    /// willing to kill, which is exactly the direction the BSOD in the kill
    /// guard's history came from. Only the liveness questions move.
    ///
    /// A PID that names no process at all skips the walk (see
    /// [`name_or_snapshot`]): a crashed server's registry is the common reason
    /// this is asked, and each walk cost 30 to 45 ms on a busy desktop, paid by
    /// the next psmux command once per dead registry.
    pub fn get_process_name_or_snapshot(pid: u32) -> Option<String> {
        name_or_snapshot(process_name_by_handle(pid), || process_name_from_snapshot(pid))
    }

    /// Executable name of `pid` from a fresh process-table snapshot, with the
    /// same `.exe`-stripped shape `get_process_name` returns (the snapshot
    /// carries the full `foo.exe`, lowercased; the handle path returns the file
    /// stem).
    ///
    /// `Duration::ZERO` on purpose: this answers a liveness question, and the
    /// cached table exists for the render path, where being one refresh behind
    /// is invisible. Serving a stale entry here would report a process that has
    /// just exited as alive and postpone the reap.
    fn process_name_from_snapshot(pid: u32) -> Option<String> {
        // PID 0 is the Toolhelp32 entry for "[System Process]" and is never a
        // real process anyone here is asking about.
        if pid == 0 {
            return None;
        }
        let table = process_table(std::time::Duration::ZERO)?;
        table
            .iter()
            .find(|(entry_pid, _, _)| *entry_pid == pid)
            .map(|(_, _, image)| image.strip_suffix(".exe").unwrap_or(image).to_string())
    }

    /// Get the current working directory of a process by PID.
    /// Reads the PEB → ProcessParameters → CurrentDirectory from the target process.
    pub fn get_process_cwd(pid: u32) -> Option<String> {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid);
            if h == 0 || h == -1 { return None; }
            let result = read_process_cwd(h);
            CloseHandle(h);
            result
        }
    }

    /// Read CWD from a process handle via NtQueryInformationProcess + ReadProcessMemory.
    ///
    /// A WOW64 (32-bit) process has two PEBs, and only the 32-bit one tracks
    /// its live current directory: the 64-bit copy reads `C:\Windows\` no
    /// matter where it was started. Every scoop shim is x86, so a pane running
    /// `nvim` through `~/scoop/shims/nvim.exe` reported `C:\Windows` until the
    /// 32-bit PEB was preferred (issue #807).
    unsafe fn read_process_cwd(h: isize) -> Option<String> {
        let (buffer, length) = match wow64_peb_address(h) {
            Some(peb32) => wow64_cwd_string(h, peb32)?,
            None => native_cwd_string(h)?,
        };
        if length == 0 || buffer == 0 { return None; }

        let char_count = (length / 2) as usize;
        let mut wchars: Vec<u16> = vec![0u16; char_count];
        let mut bytes_read: usize = 0;
        let ok = ReadProcessMemory(
            h,
            buffer,
            wchars.as_mut_ptr() as *mut u8,
            char_count * 2,
            &mut bytes_read,
        );
        if ok == 0 { return None; }

        let path = OsString::from_wide(&wchars)
            .to_string_lossy()
            .into_owned();
        // Remove trailing backslash (tmux convention) — but keep it for a
        // drive root: "C:\" trimmed to "C:" is a drive-RELATIVE path on
        // Windows, not the root (surfaced by #547's drive-root repro).
        let trimmed = path.trim_end_matches('\\');
        if trimmed.ends_with(':') {
            Some(format!("{}\\", trimmed))
        } else {
            Some(trimmed.to_string())
        }
    }

    unsafe fn read_remote<T>(h: isize, address: isize) -> Option<T> {
        let mut value: T = std::mem::zeroed();
        let mut bytes_read: usize = 0;
        let ok = ReadProcessMemory(
            h,
            address,
            &mut value as *mut T as *mut u8,
            std::mem::size_of::<T>(),
            &mut bytes_read,
        );
        if ok == 0 { None } else { Some(value) }
    }

    /// Address of the 32-bit PEB, or `None` for a process that is not WOW64.
    unsafe fn wow64_peb_address(h: isize) -> Option<isize> {
        let mut peb32: isize = 0;
        let mut ret_len: u32 = 0;
        let status = NtQueryInformationProcess(
            h,
            26, // ProcessWow64Information
            &mut peb32 as *mut isize as *mut u8,
            std::mem::size_of::<isize>() as u32,
            &mut ret_len,
        );
        if status != 0 || peb32 == 0 { None } else { Some(peb32) }
    }

    /// `(Buffer, Length)` of `CurrentDirectory.DosPath` from the 32-bit PEB.
    /// PEB32: offset 0x10 = ProcessParameters (u32).
    /// RTL_USER_PROCESS_PARAMETERS32: offset 0x24 = CurrentDirectory.DosPath.
    unsafe fn wow64_cwd_string(h: isize, peb32: isize) -> Option<(isize, u16)> {
        let params: u32 = read_remote(h, peb32 + 0x10)?;
        if params == 0 { return None; }
        let ustr: UNICODE_STRING32 = read_remote(h, params as isize + 0x24)?;
        Some((ustr.Buffer as isize, ustr.Length))
    }

    /// `(Buffer, Length)` of `CurrentDirectory.DosPath` from the PEB that
    /// matches psmux's own bitness.
    unsafe fn native_cwd_string(h: isize) -> Option<(isize, u16)> {
        let mut pbi: PROCESS_BASIC_INFORMATION = std::mem::zeroed();
        let mut ret_len: u32 = 0;
        let status = NtQueryInformationProcess(
            h,
            0, // ProcessBasicInformation
            &mut pbi as *mut _ as *mut u8,
            std::mem::size_of::<PROCESS_BASIC_INFORMATION>() as u32,
            &mut ret_len,
        );
        if status != 0 || pbi.PebBaseAddress == 0 { return None; }

        // PEB layout (x64): offset 0x20 = ProcessParameters pointer
        // PEB layout (x86): offset 0x10 = ProcessParameters pointer
        let params_ptr_offset = if std::mem::size_of::<usize>() == 8 { 0x20 } else { 0x10 };
        let params: isize = read_remote(h, pbi.PebBaseAddress + params_ptr_offset)?;
        if params == 0 { return None; }

        // RTL_USER_PROCESS_PARAMETERS CurrentDirectory.DosPath:
        // x64 offset 0x38, x86 offset 0x24
        let cwd_offset = if std::mem::size_of::<usize>() == 8 { 0x38 } else { 0x24 };
        let ustr: UNICODE_STRING = read_remote(h, params + cwd_offset)?;
        Some((ustr.Buffer, ustr.Length))
    }

    /// Append a line to ~/.psmux/autorename.log (first 100 entries only).
    ///
    /// Gated on `PSMUX_AUTORENAME_DEBUG=1`, like every other logger in
    /// `src/debug_log.rs`. It was previously UNGATED — the only logger in the
    /// tree that was — so every psmux server ever run wrote up to 100 lines of
    /// process-tree tracing from this hot path, with an open+append syscall per
    /// line. On this developer's machine it had accumulated a 703KB file. The
    /// 100-entry cap is per-process, so the file grows without bound across
    /// server restarts and the cap gives no protection against that.
    fn autorename_log(msg: &str) {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::OnceLock;
        static ENABLED: OnceLock<bool> = OnceLock::new();
        if !*ENABLED.get_or_init(|| {
            // Accept "1" or "true", matching debug_log.rs's env_enabled so every
            // debug gate in the tree behaves the same way.
            std::env::var("PSMUX_AUTORENAME_DEBUG")
                .map_or(false, |v| v == "1" || v.eq_ignore_ascii_case("true"))
        }) {
            return;
        }
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        // fetch_add returns the PREVIOUS value, so `>= 100` caps at exactly 100
        // writes (n = 0..=99); `> 100` allowed 101. This cap predates the branch;
        // aligned with the "first 100 entries" doc while touching the function.
        if n >= 100 { return; }
        let path = format!("{}/autorename.log", crate::paths::psmux_dir());
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            use std::io::Write;
            let _ = writeln!(f, "[{}] {}", crate::strftime::now_string("%H:%M:%S%.3f"), msg);
        }
    }

    /// Get the name of the foreground process in the pane.
    /// Walks the process tree from the shell PID to find the deepest
    /// non-system descendant (the user's foreground command).
    pub fn get_foreground_process_name(pid: u32) -> Option<String> {
        // Walk the process tree to find the foreground child.
        let result = find_foreground_child_pid(pid);
        match result {
            Some(target) if target != pid => {
                let name = get_process_name(target);
                autorename_log(&format!("pid={} fg_child={} name={:?}", pid, target, name));
                if let Some(n) = name {
                    return Some(n);
                }
            }
            Some(_) => {
                autorename_log(&format!("pid={} fg_child=self (no children)", pid));
            }
            None => {
                autorename_log(&format!("pid={} fg_child=None (BFS found nothing)", pid));
            }
        }
        // No foreground child found.  Return None so the caller can
        // preserve the current window name instead of briefly flashing
        // to the shell name before the child process has spawned
        // (issue #229).
        autorename_log(&format!("pid={} no_foreground_child", pid));
        None
    }

    /// Name of the pane's DEEPEST foreground descendant, for
    /// `#{pane_current_command}`.
    ///
    /// tmux answers that format with the program in front of the tty, so a
    /// pane sitting at `pwsh -> bash -> cat` must report `cat`.
    /// `get_foreground_process_name` cannot: it looks at the immediate child
    /// and steps one further only for a known wrapper name, so the real
    /// Windows shell chain (git bash alone is `bash.exe -> bash.exe`) already
    /// exhausts its budget and the answer freezes at the shell. Control tools
    /// that key off this format then mis-detect nesting and never see a command
    /// finish.
    ///
    /// Resolution is on demand, off the shared render-path snapshot, and every
    /// failure (snapshot unavailable, root has no descendants, the leaf's
    /// executable path unreadable) degrades quietly so the caller can fall back
    /// to the pane's own process name.
    pub fn get_deepest_foreground_process_name(pid: u32) -> Option<String> {
        resolve_deepest_foreground(pid, process_table(RENDER_PATH_TTL)?)
    }

    /// `get_deepest_foreground_process_name` for a caller that answers ONE
    /// question ONCE and is never asked again.
    ///
    /// Identical walk; the only difference is the freshness rule. The render
    /// path may be served a table older than the TTL while a background walk
    /// catches up (see `process_table`), because a window title or status
    /// variable is re-expanded on the next frame anyway. A one-shot
    /// `display-message -p '#{pane_current_command}'` has no next frame: the
    /// stale table IS the answer the user gets, and the refresh it kicks off
    /// only helps the query nobody is going to make. That is how
    /// `#{pane_current_command}` came to be exactly one refresh behind — a
    /// query two seconds after `ping` started still reported `pwsh`, and a
    /// query two seconds after `ping` exited still reported `ping`.
    ///
    /// tmux has no equivalent staleness: it reads the tty's foreground process
    /// group at query time, so the answer is current by construction. This
    /// matches that by bounding the age at `RENDER_PATH_TTL` and walking
    /// INLINE when the entry has expired, or when the pane has printed since
    /// it was taken (`printed_since`, see `process_table_bounded`).
    pub fn get_deepest_foreground_process_name_fresh(
        pid: u32,
        printed_since: &dyn Fn(std::time::Instant) -> bool,
    ) -> Option<String> {
        resolve_deepest_foreground(pid, process_table_bounded(RENDER_PATH_TTL, printed_since)?)
    }

    /// Shared tail of both `get_deepest_foreground_process_name` variants.
    fn resolve_deepest_foreground(pid: u32, entries: ProcTable) -> Option<String> {
        let (leaf_pid, snapshot_name) =
            deepest_descendant(&entries, pid, &mut |p| entries.creation_of(p))?;
        // The snapshot name is lowercased and carries `.exe`; the live query
        // gives the real casing. Fall back to the snapshot when the leaf is
        // gone or unopenable (an elevated process) rather than reporting the
        // shell.
        get_process_name(leaf_pid).or_else(|| {
            Some(snapshot_name.strip_suffix(".exe").unwrap_or(&snapshot_name).to_string())
        })
    }

    /// Follow the highest-PID non-system child at each level from `root_pid`
    /// down to the deepest descendant, returning `(pid, snapshot_name)`.
    /// `None` when the root has no descendants at all.
    ///
    /// Highest PID is this module's established "most recently created"
    /// heuristic (Windows exposes no console foreground process group, and
    /// Toolhelp32 carries no creation time). Each level only considers
    /// GENUINE children (`proc_tree`): a survivor whose dead parent's pid was
    /// recycled into this pane (the `vctip.exe` an MSVC link leaves behind,
    /// `explorer.exe`) is older than the pane process and is not followed.
    /// An unknown creation time is not followed either: a pane descendant
    /// runs under the server's token, so "unknown" means it already exited,
    /// and the parent is then the honest answer.  `MAX_CHAIN` stops a
    /// pathological loop.
    fn deepest_descendant(
        entries: &[ProcRowT],
        root_pid: u32,
        creation_of: super::proc_tree::CreationOf<'_>,
    ) -> Option<(u32, String)> {
        super::proc_tree::deepest_genuine_descendant(
            entries,
            root_pid,
            creation_of,
            &|r: &ProcRowT| !is_system_exe(&r.2),
        )
        .map(|r| (r.0, r.2.clone()))
    }

    /// Is a VT bridge (`wsl.exe`, `wslhost.exe`, `ssh.exe`, a distro launcher)
    /// alive anywhere in the pane's process tree?  Issue #615.
    ///
    /// When one is, no Win32 process in the pane can answer "where is the
    /// shell": `wsl.exe` keeps the working directory it was created with for
    /// its whole life while the real shell moves around inside the distro (or
    /// on another machine).  `#{pane_current_path}` uses this to decide that a
    /// directory the shell announced over OSC 7 / OSC 9;9 outranks the PEB
    /// reading it would otherwise trust.
    ///
    /// This is the render-path twin of `has_vt_bridge_descendant`: identical
    /// walk, but off the shared cached snapshot, because it runs behind every
    /// status-line repaint that mentions `#{pane_current_path}`.  It is only
    /// ever reached for a pane that actually announced a directory, so a pane
    /// without shell integration pays nothing.
    pub fn tree_has_vt_bridge_cached(root_pid: u32) -> bool {
        let entries = match process_table(RENDER_PATH_TTL) {
            Some(t) => t,
            None => return false,
        };
        tree_has_vt_bridge(&entries, root_pid, &mut |p| entries.creation_of(p))
    }

    /// `tree_has_vt_bridge_cached` for a one-shot query, with the freshness
    /// `get_foreground_cwd_fresh` has. Asked right after a shell inside `wsl`
    /// announced its folder, the render path's table did not hold the
    /// `wsl.exe` yet, so the announcement was ignored and the answer was the
    /// folder `wsl` was started from.
    pub fn tree_has_vt_bridge_fresh(
        root_pid: u32,
        printed_since: &dyn Fn(std::time::Instant) -> bool,
    ) -> bool {
        let Some(entries) = process_table_bounded(RENDER_PATH_TTL, printed_since) else {
            return false;
        };
        tree_has_vt_bridge(&entries, root_pid, &mut |p| entries.creation_of(p))
    }

    /// The walk the bridge questions share (`tree_has_vt_bridge_cached` on
    /// the render path, `tree_has_vt_bridge_fresh` for a one-shot query,
    /// `has_vt_bridge_descendant` for Ctrl+C and mouse transport): breadth
    /// first over the pane's GENUINE descendants only.
    ///
    /// A stale edge here is not a cosmetic error.  `explorer.exe` always
    /// carries the pid of the long dead userinit as its parent; a pane shell
    /// that is handed that pid would otherwise adopt every program on the
    /// desktop, and any `wsl.exe` / `ssh.exe` among them would make this pane
    /// trust OSC 7 over its own PEB, route its mouse as VT, and drop the
    /// CTRL_C_EVENT that a plain shell needs.  An unknown creation time is not
    /// followed: a bridge the pane started runs under the server's token and
    /// is always queryable, so an unqueryable one has exited or is not ours.
    fn tree_has_vt_bridge(
        entries: &[ProcRowT],
        root_pid: u32,
        creation_of: super::proc_tree::CreationOf<'_>,
    ) -> bool {
        let mut found = false;
        super::proc_tree::genuine_descendants(entries, root_pid, creation_of, &mut |r| {
            found = is_vt_bridge_exe(&r.2);
            found
        });
        found
    }

    /// Get the CWD of the foreground process in the pane.
    pub fn get_foreground_cwd(pid: u32) -> Option<String> {
        foreground_cwd_from(pid, find_foreground_child_pid(pid))
    }

    /// `get_foreground_cwd` for a one-shot query (`display-message -p`,
    /// `list-panes -F`, `split-window -c '#{pane_current_path}'`), which has
    /// no next frame to correct a stale answer.  Same walk, but the process
    /// table is never served past `RENDER_PATH_TTL`: the render-path table can
    /// predate a child the shell started moments ago (`pwsh -Command cmd.exe`
    /// for `split-window cmd.exe`), and with no child in it the walk read the
    /// wrapper's directory, so the reply was the folder the user had just left
    /// until a background refresh landed.  The same split
    /// `get_deepest_foreground_process_name_fresh` makes for
    /// `#{pane_current_command}`, with the same `printed_since`.
    pub fn get_foreground_cwd_fresh(
        pid: u32,
        printed_since: &dyn Fn(std::time::Instant) -> bool,
    ) -> Option<String> {
        let target = process_table_bounded(RENDER_PATH_TTL, printed_since)
            .and_then(|entries| foreground_child_in(&entries, pid, &mut |p| entries.creation_of(p)));
        foreground_cwd_from(pid, target)
    }

    fn foreground_cwd_from(pid: u32, foreground: Option<u32>) -> Option<String> {
        if let Some(target) = foreground {
            if target != pid {
                if let Some(cwd) = get_process_cwd(target) {
                    return Some(cwd);
                }
            }
        }
        get_process_cwd(pid)
    }

    /// Known system/infrastructure processes that should be skipped when
    /// walking the process tree to find the user's foreground command.
    fn is_system_exe(name: &str) -> bool {
        matches!(name,
            "conhost.exe" | "csrss.exe" | "dwm.exe" | "services.exe"
            | "svchost.exe" | "wininit.exe" | "winlogon.exe"
            | "openconsole.exe" | "runtimebroker.exe"
        )
    }

    /// Known shell/wrapper executables where the meaningful foreground
    /// command is one level deeper (e.g. `cmd /c foo`, `bash -c foo`,
    /// `npx tool`).  When the immediate child is one of these, we look
    /// at *its* immediate child instead.
    fn is_wrapper_exe(name: &str) -> bool {
        let stem = name.strip_suffix(".exe").unwrap_or(name);
        matches!(stem,
            "cmd" | "bash" | "sh" | "dash" | "zsh" | "fish"
            | "npx" | "npm" | "pnpm" | "yarn" | "bunx"
            | "env" | "sudo" | "runas"
        )
    }

    /// Walk the process tree from `root_pid` downward and return the PID of
    /// the process most likely to be the user's foreground command.
    ///
    /// Strategy: pick the immediate non-system child of `root_pid`.  This
    /// matches tmux's effective behaviour (`tcgetpgrp` returns the process
    /// that took TTY foreground, which is the program the user launched from
    /// the shell).  For known wrapper processes (cmd, bash, npx, ...) we
    /// look one level deeper so the meaningful program is returned instead
    /// of the wrapper.
    fn find_foreground_child_pid(root_pid: u32) -> Option<u32> {
        // Render-path caller: reuse a recent snapshot rather than walking every
        // process on the machine per repaint. See `process_table`.
        let entries = match process_table(RENDER_PATH_TTL) {
            Some(t) => t,
            None => {
                autorename_log(&format!("root={} SNAPSHOT FAILED", root_pid));
                return None;
            }
        };

        autorename_log(&format!("root={} snapshot_entries={}", root_pid, entries.len()));
        foreground_child_in(&entries, root_pid, &mut |p| entries.creation_of(p))
    }

    /// The pure core of [`find_foreground_child_pid`], creation time source
    /// injected.  Only GENUINE children count (`proc_tree`): a survivor whose
    /// dead parent's pid was recycled into this pane is older than the pane
    /// process, and adopting it named the window after it (automatic-rename),
    /// reported ITS working directory as `#{pane_current_path}` (so
    /// `split-window -c` opened in the wrong folder), and fed the wheel's
    /// legacy pager check the wrong name.  Unknown creation time: not followed
    /// (an exited child), the same rule as every other walk in this module.
    fn foreground_child_in(
        entries: &[ProcRowT],
        root_pid: u32,
        creation_of: super::proc_tree::CreationOf<'_>,
    ) -> Option<u32> {
        let not_system = |r: &ProcRowT| !is_system_exe(&r.2);
        // Pick the immediate child.  When several exist, prefer the largest
        // PID (most recently created) among the genuine ones.
        let Some(direct) = super::proc_tree::highest_genuine_child(
            entries, root_pid, &mut *creation_of, &not_system,
        ) else {
            autorename_log(&format!("root={} no_direct_children", root_pid));
            return None;
        };
        let mut chosen_pid = direct.0;
        let chosen_name = &direct.2;

        autorename_log(&format!("root={} immediate_child={} name={}", root_pid, chosen_pid, chosen_name));

        // If the immediate child is a known wrapper (cmd, bash, npx, ...),
        // look one level deeper for the real program.
        if is_wrapper_exe(chosen_name) {
            if let Some(gc) = super::proc_tree::highest_genuine_child(
                entries, chosen_pid, &mut *creation_of, &not_system,
            ) {
                autorename_log(&format!(
                    "root={} wrapper={} skip_to_grandchild={} name={}",
                    root_pid, chosen_name, gc.0, gc.2
                ));
                chosen_pid = gc.0;
            }
        }

        autorename_log(&format!("root={} selected={}", root_pid, chosen_pid));
        Some(chosen_pid)
    }

    /// One `(pid, ppid, lowercased_exe_name)` row per process on the machine.
    type ProcRowT = (u32, u32, String);

    /// A process table plus the creation times its walks have looked up.
    ///
    /// Every walk validates the edges it follows by creation time
    /// (`proc_tree`), and the render path walks the same cached table up to
    /// several times per frame.  A pid's creation time cannot change while
    /// one table is the truth, so the lookups are memoised HERE, on the table:
    /// the memo is created empty with each walk and dropped with the table
    /// when a refresh replaces it, so it can never outlive the snapshot it
    /// describes.  A render path walk over a warm table therefore costs hash
    /// lookups, not `OpenProcess` calls, and the first walk after a refresh
    /// pays one lookup per edge actually followed (a handful per pane).
    pub(crate) struct ProcSnapshot {
        rows: Vec<ProcRowT>,
        creation: std::sync::Mutex<std::collections::HashMap<u32, Option<u64>>>,
    }

    impl ProcSnapshot {
        /// Creation time of `pid`, memoised for the life of this table.
        pub(crate) fn creation_of(&self, pid: u32) -> Option<u64> {
            if let Some(hit) = self
                .creation
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&pid)
            {
                return *hit;
            }
            // Query outside the lock; a racing duplicate query is harmless
            // (same pid, same answer).
            let created = super::process_kill::process_creation_time(pid);
            self.creation
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(pid, created);
            created
        }

        /// How many creation times this table has memoised (tests and the
        /// micro benchmark read it).
        #[cfg(test)]
        pub(crate) fn memo_len(&self) -> usize {
            self.creation.lock().unwrap_or_else(|e| e.into_inner()).len()
        }
    }

    impl From<Vec<ProcRowT>> for ProcSnapshot {
        fn from(rows: Vec<ProcRowT>) -> Self {
            ProcSnapshot { rows, creation: std::sync::Mutex::new(std::collections::HashMap::new()) }
        }
    }

    impl std::ops::Deref for ProcSnapshot {
        type Target = Vec<ProcRowT>;
        fn deref(&self) -> &Self::Target {
            &self.rows
        }
    }

    type ProcTable = std::sync::Arc<ProcSnapshot>;

    static PROC_TABLE_CACHE: std::sync::LazyLock<
        std::sync::Mutex<Option<(std::time::Instant, ProcTable)>>,
    > = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

    thread_local! {
        /// Count of REAL `CreateToolhelp32Snapshot` walks performed by THIS
        /// thread, as opposed to cache hits. The whole point of this module's
        /// caching is a number that does not scale with the frame rate, so the
        /// number is made observable rather than inferred from a timing
        /// measurement, which would be flaky on a loaded machine.
        ///
        /// Per-thread rather than global specifically so the tests are not at
        /// the mercy of the parallel test suite: several other test modules
        /// reach this code through `#{pane_current_command}` and friends, and a
        /// global counter would let their walks inflate another test's delta.
        pub(crate) static PROC_TABLE_WALKS: std::cell::Cell<u64> =
            const { std::cell::Cell::new(0) };
    }

    thread_local! {
        /// A fresh table pinned for the duration of ONE Ctrl+C routing
        /// decision (`pin_fresh`). While set, every `Duration::ZERO` caller on
        /// this thread is served it instead of walking again.
        static PINNED_TABLE: std::cell::RefCell<Option<ProcTable>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Restores the previous pin (normally none) when dropped.
    pub struct PinnedTable {
        prev: Option<ProcTable>,
    }

    impl Drop for PinnedTable {
        fn drop(&mut self) {
            let prev = self.prev.take();
            PINNED_TABLE.with(|p| *p.borrow_mut() = prev);
        }
    }

    /// Take ONE fresh walk and answer every live-tree question on this thread
    /// from it until the guard drops.
    ///
    /// The Ctrl+C router asks about a dozen questions of the process tree
    /// (foreground leaf, its pid, bridge leaf, bridge descendant, childless
    /// fallback, recent bridge, then one per console member and the bridge
    /// and native-app checks over the membership). Each used to be its own
    /// `Duration::ZERO` walk at 9-11ms, so one Ctrl+C took 9 walks, 94-103ms,
    /// measured with `PSMUX_PTY_TRACE` `W` lines, all on the server thread that
    /// writes keystrokes into ConPTY: the 0x03 and every key typed behind it
    /// waited that long. Answering them from one table is also what the router
    /// already wants: a verdict and the identity it was based on should describe
    /// the same moment.
    pub fn pin_fresh() -> PinnedTable {
        let fresh = walk_process_table();
        let prev = PINNED_TABLE.with(|p| std::mem::replace(&mut *p.borrow_mut(), fresh));
        PinnedTable { prev }
    }

    thread_local! {
        /// Set while a `pin_on_first_walk` guard is alive: the first
        /// `Duration::ZERO` walk on this thread is pinned for the rest of it.
        static PIN_ON_FIRST_WALK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Restores the previous pin and lazy flag when dropped.
    pub struct LazyPin {
        prev_flag: bool,
        prev_table: Option<ProcTable>,
    }

    impl Drop for LazyPin {
        fn drop(&mut self) {
            PIN_ON_FIRST_WALK.with(|f| f.set(self.prev_flag));
            let prev = self.prev_table.take();
            PINNED_TABLE.with(|p| *p.borrow_mut() = prev);
        }
    }

    /// Like [`pin_fresh`], but the walk is only taken if something on this
    /// thread actually asks for a fresh table before the guard drops, and then
    /// only once.
    ///
    /// For the startup registry sweep, which runs before every psmux command:
    /// most registries are answered by their process handle and never need the
    /// table, so a sweep must not pay a walk up front, but the ones that do
    /// (a live server in another Terminal Services session, #650) used to pay
    /// one full walk EACH, 30 to 45 ms apiece on a busy desktop. One sweep is
    /// a few milliseconds long, the same scale as one Ctrl+C decision, so one
    /// table answering all of it is as fresh as the question needs.
    pub fn pin_on_first_walk() -> LazyPin {
        let prev_flag = PIN_ON_FIRST_WALK.with(|f| f.replace(true));
        let prev_table = PINNED_TABLE.with(|p| p.borrow().clone());
        LazyPin { prev_flag, prev_table }
    }

    /// Re-walk the pinned table when it does not know one of `pids`.
    ///
    /// The console membership is enumerated after attaching, i.e. after the
    /// pin was taken, so a process that joined the console in between (a
    /// bridge launched that instant) would be invisible to the bridge checks.
    /// Only then is a second walk paid. No-op without a pin.
    pub fn repin_unless_known(pids: &[u32]) {
        let missing = PINNED_TABLE.with(|p| {
            p.borrow().as_ref().is_some_and(|t| {
                pids.iter().any(|pid| !t.iter().any(|(p2, _, _)| p2 == pid))
            })
        });
        if missing {
            let fresh = walk_process_table();
            PINNED_TABLE.with(|p| *p.borrow_mut() = fresh);
        }
    }

    /// Enumerate every process on the machine, with an optional freshness bound.
    ///
    /// `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)` walks the whole system —
    /// ~340 processes on a normal desktop — and three separate functions here
    /// used to do it independently, with their own identical copy of the
    /// enumeration loop and no caching between them.
    ///
    /// That was fine when the callers were rare (a Ctrl+C, a mouse click) and
    /// catastrophic once `#{pane_current_command}` and `#{pane_current_path}`
    /// reached it: both are expanded on the server's per-output render path, so
    /// a status bar or window title referencing them took TWO full snapshots per
    /// repaint — i.e. per keystroke, on the same thread that delivers keystrokes
    /// to ConPTY. `window_ops::scroll_foreground_classify` had already hit this
    /// and worked around it with its own 2s per-pane cache; the format path had
    /// no such guard.
    ///
    /// `max_age` is per-caller on purpose rather than a single global TTL:
    /// reusing a snapshot changes what a caller can observe, and the paths that
    /// route Ctrl+C and mouse events are not places to introduce staleness for a
    /// performance win they do not need. They pass `Duration::ZERO` and always
    /// enumerate fresh; only the render-path callers opt into reuse.
    ///
    /// Returns `None` only when the snapshot itself fails. Failures are never
    /// cached.
    fn process_table(max_age: std::time::Duration) -> Option<ProcTable> {
        if max_age.is_zero() {
            // Inside one Ctrl+C routing decision every live-tree question is
            // answered from the table that decision pinned; see `pin_fresh`.
            if let Some(table) = PINNED_TABLE.with(|p| p.borrow().clone()) {
                return Some(table);
            }
            if PIN_ON_FIRST_WALK.with(|f| f.get()) {
                let fresh = walk_process_table();
                if let Some(table) = &fresh {
                    PINNED_TABLE.with(|p| *p.borrow_mut() = Some(std::sync::Arc::clone(table)));
                }
                return fresh;
            }
        }
        if !max_age.is_zero() {
            // Recover a poisoned lock rather than skipping the cache. The inner
            // value is only ever a fully-published entry or None (the critical
            // sections are a single assignment / a clone), so `into_inner` is
            // safe, and silently disabling the cache for the rest of the process
            // after some unrelated panic is the outcome worth avoiding. Matches
            // the recovery the tests use.
            let cached = {
                let guard = PROC_TABLE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .as_ref()
                    .map(|(at, table)| (*at, std::sync::Arc::clone(table)))
            };
            if let Some((at, table)) = cached {
                if at.elapsed() < max_age {
                    return Some(table);
                }
                // Expired, and a render-path caller must still not pay for the
                // refresh. The walk takes a measured 9-11ms on this machine,
                // and this function is reached from the server's event loop —
                // the one thread that also writes keystrokes into ConPTY and
                // builds frames. Walking here put that whole cost on the
                // keystroke path once a second per pane, measured as a 9-11ms
                // stall between a pane parser publishing an echo and the loop
                // pushing the frame, and it was the entire remaining tail of
                // keystroke-to-screen latency (p90 12ms against a 2ms median).
                //
                // So hand back the table we have and refresh behind it. The
                // staleness this buys is bounded by the refresh, not by the
                // age of the entry: one call is served the old table and every
                // call after the walk lands is fresh. There is no age at which
                // walking inline becomes the better answer, because the most
                // expensive place to do it is exactly the one that looks
                // cheapest — the first keystroke after a pause, where nothing
                // has asked for a while so the entry is oldest AND the user is
                // watching that character appear.
                //
                // Every render-path caller answers a window title or a status
                // variable, so being one refresh behind is invisible. The
                // callers that must not be stale (Ctrl+C routing, mouse
                // transport selection) pass `Duration::ZERO` and never reach
                // this branch.
                //
                // "Render path" is the load-bearing word, and it was briefly
                // wrong: `#{pane_current_command}` reaches this code on the
                // render path AND as the answer to a one-shot
                // `display-message -p` / `list-panes -F`, where there is no
                // next frame to correct the stale answer. That route now calls
                // `process_table_bounded` instead — see its doc comment for the
                // full policy split.
                if !PROC_TABLE_REFRESHING.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    std::thread::spawn(|| {
                        // Clear the flag on the way out even if the walk
                        // panics: leaving it set would freeze the table for the
                        // life of the process.
                        struct Clear;
                        impl Drop for Clear {
                            fn drop(&mut self) {
                                PROC_TABLE_REFRESHING
                                    .store(false, std::sync::atomic::Ordering::Release);
                            }
                        }
                        let _clear = Clear;
                        let _ = walk_process_table();
                    });
                }
                return Some(table);
            }
        }

        // No entry at all: a cold cache, or a `Duration::ZERO` caller that must
        // see the live tree. Walk inline.
        walk_process_table()
    }

    /// When the cached process table was taken, read BEFORE a render-path
    /// lookup (automatic-rename). The lookup is served that table or a newer
    /// one, so this is never later than the data the answer came from.
    /// `None`: no table cached yet, the lookup walks inline and is fresh.
    ///
    /// automatic-rename needs it because the render path may hand back a
    /// table from before the program started (see `process_table`) and,
    /// unlike a status bar, a rename is not re-asked on the next frame: it
    /// waits for new output. Knowing the table's age lets the caller keep the
    /// check owed until a table newer than the output arrives (#1162).
    pub fn process_table_stamp() -> Option<std::time::Instant> {
        PROC_TABLE_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(at, _)| *at)
    }

    /// Like [`process_table`], but an entry older than `max_age` is never
    /// SERVED: the refresh happens inline, on the calling thread, and the
    /// caller gets the result of it.
    ///
    /// Who gets which function is the whole policy, so state it once here:
    ///
    /// - [`process_table`] — the RENDER path. Window titles, status variables,
    ///   automatic-rename: everything that is re-expanded on the next frame and
    ///   therefore may be one refresh behind. Never walks on the caller's
    ///   thread once the cache is warm, which is what keeps a 9-11ms system
    ///   enumeration off the server event loop that also delivers keystrokes to
    ///   ConPTY.
    /// - `process_table_bounded` — an explicit QUERY. A command reply
    ///   (`display-message -p`, `list-panes -F`, `if-shell`, `run-shell`, a
    ///   hook, control mode) is the only answer its caller will ever see, so it
    ///   must not be stale. It still reuses an entry younger than `max_age` as
    ///   long as the pane has printed nothing since that entry was taken, so a
    ///   pane that is quiet costs one inline walk per TTL at most, however
    ///   often it is asked, and one command never walks twice (`query_scope`).
    /// - `process_table(Duration::ZERO)` — Ctrl+C routing and mouse transport
    ///   selection. Always a live walk; a stale process tree there misroutes a
    ///   real keypress or click.
    ///
    /// The age alone is not enough. An entry can be 100 ms old and still
    /// predate the program whose prompt is on the screen: automatic-rename
    /// asks for a table as soon as a shell prints (#1162), which is just
    /// before the program it starts exists, and the query that follows the
    /// program's prompt was then answered from that table. `printed_since`
    /// says whether the pane printed after a given moment; if it did, the
    /// entry may be missing what printed, and the query walks.
    fn process_table_bounded(
        max_age: std::time::Duration,
        printed_since: &dyn Fn(std::time::Instant) -> bool,
    ) -> Option<ProcTable> {
        if !max_age.is_zero() {
            let cached = {
                let guard = PROC_TABLE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .as_ref()
                    .map(|(at, table)| (*at, std::sync::Arc::clone(table)))
            };
            if let Some((at, table)) = cached {
                let this_command = QUERY_FROM.with(|q| q.get()).is_some_and(|from| at >= from);
                if this_command || (at.elapsed() < max_age && !printed_since(at)) {
                    return Some(table);
                }
            }
        }
        walk_process_table()
    }

    thread_local! {
        /// When the command this thread is serving began (`query_scope`).
        static QUERY_FROM: std::cell::Cell<Option<std::time::Instant>> =
            const { std::cell::Cell::new(None) };
    }

    /// Puts the previous start back when dropped.
    pub struct QueryScope {
        prev: Option<std::time::Instant>,
    }

    impl Drop for QueryScope {
        fn drop(&mut self) {
            QUERY_FROM.with(|q| q.set(self.prev));
        }
    }

    /// One command is being served until the guard drops. A process table
    /// taken since then answers all of it, so `list-panes -a -F` over many
    /// busy panes walks once and not once per pane. Takes no walk itself.
    pub fn query_scope() -> QueryScope {
        let prev = QUERY_FROM.with(|q| q.replace(Some(std::time::Instant::now())));
        QueryScope { prev }
    }

    /// True while the background refresh thread is inside a walk, so at most
    /// one extra thread ever exists for this.
    static PROC_TABLE_REFRESHING: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// Enumerate every process on the machine and publish the result to the
    /// shared cache. Always a real `CreateToolhelp32Snapshot` walk.
    fn walk_process_table() -> Option<ProcTable> {
        PROC_TABLE_WALKS.with(|c| c.set(c.get() + 1));
        // `W` in PSMUX_PTY_TRACE: one line per real CreateToolhelp32Snapshot.
        // The walk costs 9-11ms on a desktop, so "how often does an idle server
        // do this" is a number worth being able to read off a trace instead of
        // inferring. Off by default; one relaxed atomic load when unset.
        crate::pty_trace::mark_plain("W", 0);
        // Dated before the snapshot: a process that starts while the rows are
        // being read may be missing, so the table must not claim to be newer.
        let taken = std::time::Instant::now();
        let entries = unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE || snap == 0 {
                return None;
            }
            let mut entries: Vec<(u32, u32, String)> = Vec::with_capacity(512);
            let mut pe: PROCESSENTRY32W = std::mem::zeroed();
            pe.dw_size = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            if Process32FirstW(snap, &mut pe) != 0 {
                entries.push((pe.th32_process_id, pe.th32_parent_process_id, exe_name_from_entry(&pe)));
                while Process32NextW(snap, &mut pe) != 0 {
                    entries.push((pe.th32_process_id, pe.th32_parent_process_id, exe_name_from_entry(&pe)));
                }
            }
            CloseHandle(snap);
            entries
        };

        let table: ProcTable = std::sync::Arc::new(ProcSnapshot::from(entries));
        // Publish even for a ZERO-max_age caller: it paid for the walk, so a
        // later render-path caller may as well reuse it. Recover a poisoned lock
        // here too (see the read site above) so a panic elsewhere cannot leave
        // the cache permanently unpopulated.
        {
            let mut guard = PROC_TABLE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some((taken, std::sync::Arc::clone(&table)));
        }
        Some(table)
    }

    /// Freshness bound for the render path (`#{pane_current_command}`,
    /// `#{pane_current_path}`, automatic-rename).
    ///
    /// These feed a status bar and a window title, where a fraction of a second
    /// of lag is invisible, and they are re-expanded on every frame. 250ms caps
    /// the cost at 4 snapshots/second no matter how fast a pane is drawing,
    /// while still updating a window title fast enough to look instant.
    /// automatic-rename separately throttles itself to 1/s per pane, so it is
    /// unaffected by this bound in practice.
    const RENDER_PATH_TTL: std::time::Duration = std::time::Duration::from_millis(250);

    /// Extract the lowercased executable name from a PROCESSENTRY32W.
    fn exe_name_from_entry(pe: &PROCESSENTRY32W) -> String {
        let nul = pe.sz_exe_file.iter().position(|&c| c == 0).unwrap_or(pe.sz_exe_file.len());
        String::from_utf16_lossy(&pe.sz_exe_file[..nul]).to_lowercase()
    }

    /// Check if an executable name is a VT bridge process (WSL, SSH, etc.)
    /// that requires VT mouse injection instead of Win32 console injection.
    fn is_vt_bridge_exe(name: &str) -> bool {
        let stem = name.strip_suffix(".exe").unwrap_or(name);
        matches!(stem, "wsl" | "ssh" | "ubuntu" | "debian" | "kali"
                      | "fedoraremix" | "opensuse-leap" | "sles" | "arch")
            || stem.starts_with("wsl")
    }

    /// Native Windows shell executables.  Used by the Ctrl+C router to decide
    /// whether a pane's foreground process expects a console interrupt signal
    /// (shells) or should instead receive raw 0x03 and handle Ctrl+C itself
    /// (live raw-mode TUIs like Copilot CLI, vim, nvim).
    pub fn is_shell_exe(name: &str) -> bool {
        let stem = name.strip_suffix(".exe").unwrap_or(name);
        matches!(stem,
            "pwsh" | "powershell" | "cmd" | "command"
            | "bash" | "sh" | "dash" | "zsh" | "fish"
            | "ksh" | "tcsh" | "csh" | "nu" | "elvish" | "xonsh" | "busybox"
        )
    }

    /// Classify the foreground process of the pane rooted at `root_pid` for the
    /// purpose of Ctrl+C routing.
    ///
    /// Walks the process tree from `root_pid` down to the deepest foreground
    /// leaf (the highest-PID child at each level — a most-recently-created
    /// heuristic, since Windows exposes no real console foreground group), so
    /// nested wrapper chains such as `pwsh -> cmd -> node` resolve to the
    /// actual running program rather than stopping at the first wrapper.
    ///
    /// If `root_pid` has no non-system children, the root process itself is
    /// classified.  This covers both a bare shell prompt (root is pwsh/cmd ->
    /// shell) and a pane spawned via `create_window_raw` that directly exec'd a
    /// program with no shell wrapper (root may be a live TUI -> not a shell).
    ///
    /// Returns:
    ///   `Some(true)`  — the foreground is a shell or a VT bridge (wsl/ssh).
    ///                   These expect a console `CTRL_C_EVENT`.
    ///   `Some(false)` — a live non-shell program (Copilot CLI, vim, ...) owns
    ///                   the console; it should receive raw 0x03 and decide for
    ///                   itself (copy selection vs. interrupt).
    ///   `None`        — the process snapshot could not be taken; the caller
    ///                   should fall back to its default behavior.
    pub fn foreground_is_shell(root_pid: u32) -> Option<bool> {
        match foreground_leaf_name(root_pid)? {
            Some(name) => Some(is_shell_exe(&name) || is_vt_bridge_exe(&name)),
            // Root not present in the snapshot (rare race): default to shell
            // so the established interrupt behavior is preserved.
            None => Some(true),
        }
    }

    /// The PID of the pane's deepest foreground leaf (issue #613).
    ///
    /// `foreground_is_shell` throws the pid away and keeps only the
    /// classification.  The wheel authorization latch needs the identity: the
    /// thing it anchors to is "the process that asked for the mouse", and a
    /// name cannot be checked for liveness.  Returns `None` when the snapshot
    /// fails or the root has no foreground leaf distinct from itself, in which
    /// case the caller falls back to the pane's root child pid.
    pub fn foreground_leaf_pid(root_pid: u32) -> Option<u32> {
        let entries = process_table(std::time::Duration::ZERO)?;
        deepest_descendant(&entries, root_pid, &mut |p| entries.creation_of(p)).map(|(pid, _)| pid)
    }

    /// Is `pid` the pane root itself or one of its descendants (issue #613)?
    ///
    /// Guards the wheel latch against PID reuse: an owner pid that has died and
    /// been recycled by an unrelated process elsewhere on the machine is not
    /// this pane's application, and the latch must not survive on its liveness.
    pub fn pid_in_pane_tree(root_pid: u32, pid: u32) -> bool {
        if pid == root_pid {
            return process_table(std::time::Duration::from_millis(250))
                .is_some_and(|t| t.iter().any(|(p, _, _)| *p == pid));
        }
        let Some(entries) = process_table(std::time::Duration::from_millis(250)) else {
            return false;
        };
        // Every step up validates its edge (`proc_tree::is_genuine_descendant`).
        // Without that, the reuse this function exists to catch came straight
        // back one level up: an unrelated process holding the owner's recycled
        // pid, whose own dead parent's pid had been recycled into this pane,
        // kept the latch alive.  Unknown creation time: not in the tree (the
        // owner exited, which is exactly when the latch must expire).
        super::proc_tree::is_genuine_descendant(&entries, root_pid, pid, &mut |p| {
            entries.creation_of(p)
        })
    }

    /// True when the pane's deepest foreground process is a VT bridge
    /// (wsl.exe, ssh.exe, ...).  Used by the Ctrl+C router (issue #491):
    /// bridges read raw bytes from their console and forward 0x03 into the
    /// guest as SIGINT themselves, so they must NOT be hit with a
    /// console-wide CTRL_C_EVENT broadcast.
    pub fn foreground_is_vt_bridge(root_pid: u32) -> bool {
        matches!(foreground_leaf_name(root_pid), Some(Some(name)) if is_vt_bridge_exe(&name))
    }

    /// Snapshot the process table and resolve the deepest foreground leaf
    /// under `root_pid`.  Outer `None` = snapshot failed; inner `None` =
    /// root absent from the snapshot (rare race).
    ///
    /// Routes through the shared `process_table()` cache like the other walkers
    /// in this module. Both callers (`foreground_is_shell`,
    /// `foreground_is_vt_bridge`) run on the Ctrl+C path — real user input, not
    /// per frame — so this passes `Duration::ZERO` and always enumerates fresh:
    /// misrouting an interrupt off a stale process tree would be a real bug.
    fn foreground_leaf_name(root_pid: u32) -> Option<Option<String>> {
        let entries = process_table(std::time::Duration::ZERO)?;

        // Descend to the deepest foreground leaf, skipping system processes
        // (see `deepest_descendant`).
        let leaf_name = deepest_descendant(&entries, root_pid, &mut |p| entries.creation_of(p))
            .map(|(_, name)| name);

        // The process whose Ctrl+C behavior matters is the deepest
        // foreground leaf.  If the root has no children, classify the root
        // itself — a bare shell prompt resolves to pwsh/cmd (shell), while a
        // directly-exec'd pane (create_window_raw) resolves to the program
        // it ran, which may be a live TUI that must NOT be force-signalled.
        Some(leaf_name.or_else(|| {
            entries.iter()
                .find(|(pid, _, _)| *pid == root_pid)
                .map(|(_, _, name)| name.clone())
        }))
    }

    /// True when the pane root has no visible non-system children in the
    /// process table, i.e. `foreground_leaf_name` would fall back to
    /// classifying the root itself.  Used by the Ctrl+C router's boot-window
    /// guard (issue #579): this childless state is exactly when the walk
    /// cannot attribute a service-parented bridge (a booting wsl.exe) to the
    /// pane, so a "bare shell prompt" classification is untrustworthy.
    pub fn foreground_fell_back_to_root(root_pid: u32) -> bool {
        let entries = match process_table(std::time::Duration::ZERO) {
            Some(t) => t,
            None => return false,
        };
        fell_back_to_root_in(&entries, root_pid, &mut |p| entries.creation_of(p))
    }

    /// Pure core of [`foreground_fell_back_to_root`].  It must count children
    /// exactly the way `deepest_descendant` does, genuine edges only: a
    /// survivor whose dead parent's pid was recycled into the pane shell would
    /// otherwise make a childless shell look busy, and the #579 boot window
    /// guard (which only runs on the childless fallback) would stand down
    /// while a booting wsl.exe is exposed to the CTRL_C_EVENT broadcast.
    fn fell_back_to_root_in(
        entries: &[ProcRowT],
        root_pid: u32,
        creation_of: super::proc_tree::CreationOf<'_>,
    ) -> bool {
        super::proc_tree::highest_genuine_child(
            entries,
            root_pid,
            creation_of,
            &|r: &ProcRowT| !is_system_exe(&r.2),
        )
        .is_none()
    }

    /// True when a VT bridge CLIENT executable (wsl.exe, ssh.exe,
    /// wslhost.exe, ...) is alive anywhere on the system.  Deliberately
    /// unscoped: during the WSL boot window the bridge is parented by
    /// wslservice and attached to no console, so no pane-scoped attribution
    /// can see it (issue #579).
    ///
    /// MUST exclude `wslservice.exe`: it is a Windows service that stays
    /// resident forever once WSL has run, and `is_vt_bridge_exe`'s `wsl*`
    /// prefix matches it.  Counting it made this check permanently true on
    /// any WSL-installed machine, which made the childless-fallback guard
    /// fire on every bare-prompt Ctrl+C and (with the PROCESSED_INPUT strip)
    /// broke cancelling an in-process cmdlet like `Start-Sleep`
    /// (measured: test_issue231's inter-test C-c stopped working).
    ///
    /// Excluding the service is NOT sufficient on its own — see
    /// `recently_started_vt_bridge`.  A real `wsl.exe`/`ssh.exe` the user
    /// left running in some other window is also alive "anywhere on the
    /// system", and counting it broke exactly the same `Start-Sleep` cancel
    /// for every pane on the machine.  The Ctrl+C boot-window guard therefore
    /// uses the age-bounded variant; this unbounded one is kept for tests and
    /// for callers that genuinely want "is any bridge alive at all".
    pub fn any_vt_bridge_running() -> bool {
        let entries = match process_table(std::time::Duration::ZERO) {
            Some(t) => t,
            None => return false,
        };
        entries.iter().any(|(_, _, name)| is_system_wide_bridge_candidate(name))
    }

    /// Name test shared by the system-wide bridge checks: a VT bridge CLIENT,
    /// excluding the resident `wslservice.exe` (see `any_vt_bridge_running`).
    fn is_system_wide_bridge_candidate(name: &str) -> bool {
        !is_wsl_service_exe(name) && is_vt_bridge_exe(name)
    }

    /// The resident WSL service, which the system-wide bridge checks set apart
    /// from the bridge clients it starts (see `any_vt_bridge_running`).
    fn is_wsl_service_exe(name: &str) -> bool {
        name.strip_suffix(".exe").unwrap_or(name) == "wslservice"
    }

    /// How recently a bridge must have started to be treated as "possibly the
    /// one this pane is booting" by the Ctrl+C boot-window guard.
    ///
    /// The reproduced #579 window is ~1-2s of cold WSL boot (the injected
    /// Ctrl+C in the regression test lands 900ms after the launch).  10s is a
    /// deliberately generous multiple of that so a slow cold boot on a loaded
    /// machine is still covered, while being far below the lifetime of the
    /// long-lived bridges that caused the false positive (a `wsl.exe` a user
    /// left open is minutes to days old).
    pub const BRIDGE_BOOT_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

    /// Current system time in FILETIME ticks (100ns since 1601).
    fn now_filetime_ticks() -> u64 {
        #[allow(non_snake_case)]
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct FILETIME { dwLowDateTime: u32, dwHighDateTime: u32 }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetSystemTimeAsFileTime(lp: *mut FILETIME);
        }
        unsafe {
            let mut ft = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            GetSystemTimeAsFileTime(&mut ft);
            ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
        }
    }

    /// Wall-clock age of a live process, or `None` when its creation time
    /// cannot be read (already gone, or a security context we cannot open
    /// even with `PROCESS_QUERY_LIMITED_INFORMATION`).
    pub fn process_age(pid: u32) -> Option<std::time::Duration> {
        #[allow(non_snake_case)]
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct FILETIME { dwLowDateTime: u32, dwHighDateTime: u32 }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetProcessTimes(
                h_process: isize,
                lp_creation: *mut FILETIME,
                lp_exit: *mut FILETIME,
                lp_kernel: *mut FILETIME,
                lp_user: *mut FILETIME,
            ) -> i32;
        }
        let created = unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h == 0 || h == INVALID_HANDLE {
                return None;
            }
            let mut creation = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let mut exit = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let mut kernel = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let mut user = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let ok = GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user);
            CloseHandle(h);
            if ok == 0 {
                return None;
            }
            ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64)
        };
        // A clock step backwards (NTP correction) can make `now` precede the
        // creation stamp; saturate to zero rather than wrap to ~584 years.
        let ticks = now_filetime_ticks().saturating_sub(created);
        Some(std::time::Duration::from_nanos(ticks.saturating_mul(100)))
    }

    /// The PID of a VT bridge CLIENT (`wsl.exe`, `ssh.exe`, `wslhost.exe`,
    /// ...) that started within `max_age`, if one is alive anywhere on the
    /// system.  The age-bounded replacement for `any_vt_bridge_running` on
    /// the Ctrl+C boot-window guard (issue #579).
    ///
    /// Why the bound is the right discriminator: the guard exists ONLY for
    /// the ~1-2s cold-boot window in which a bridge the pane just launched is
    /// parented by `wslservice` and attached to no console, so every
    /// pane-scoped attribution (leaf walk, descendant BFS, console
    /// membership) is structurally blind to it.  A bridge that has been alive
    /// for longer than that is either already visible to those precise checks
    /// or is nothing to do with this pane at all — and treating it as ours
    /// suppressed the CTRL_C_EVENT broadcast for every ordinary shell pane on
    /// the machine, which is what broke `send-keys C-c` against an in-process
    /// cmdlet such as `Start-Sleep` whenever ANY unrelated `wsl.exe` was
    /// alive (measured: mode 0x01F7 stripped, raw 0x03 ignored by pwsh).
    ///
    /// A candidate whose creation time cannot be read is NOT counted: the
    /// boot-window bridge the guard defends was launched by the pane's own
    /// shell and therefore runs under our token, where
    /// `PROCESS_QUERY_LIMITED_INFORMATION` always succeeds.  An unopenable
    /// process (another user, higher integrity) is by construction not ours.
    ///
    /// Nor is a candidate that a live process of its own started: this is the
    /// counted half of `boot_window_bridges`, which says why.
    pub fn recently_started_vt_bridge(max_age: std::time::Duration) -> Option<(u32, std::time::Duration)> {
        boot_window_bridges(max_age).unattributed
    }

    /// What the boot-window scan found among the VT bridge clients that
    /// started within the window.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct BootWindowBridges {
        /// A fresh bridge that nothing ties to a starter, which is the one the
        /// guard counts.  `(bridge pid, age)`.
        pub unattributed: Option<(u32, std::time::Duration)>,
        /// A fresh bridge that a live process of its own started, which the
        /// guard leaves out.  `(bridge pid, launcher pid, age)`, kept so the
        /// router's log can name it.
        pub launched: Option<(u32, u32, std::time::Duration)>,
    }

    /// The VT bridge clients that started within `max_age`, sorted into the
    /// one the Ctrl+C boot-window guard counts and the one it leaves out
    /// (issue #579).
    ///
    /// Age is necessary and not sufficient.  The guard is for a bridge that
    /// no pane-scoped check can attribute, and a bridge whose parent is a
    /// live process is attributed already: that parent started it.  A `git
    /// fetch` over SSH (an `ssh.exe` alive for 2 to 4 s), a `wsl` or `ssh`
    /// typed in another pane or window, a `wsl.exe` an editor or Docker
    /// Desktop runs: each was fresh, so each made every childless pane on the
    /// machine drop its interrupt for 10 s (measured: a pwsh in `Start-Sleep`
    /// ran on after `send-keys C-c`, 1 press in 24 on a machine that pulls a
    /// repository over SSH once a minute).
    ///
    /// That parent cannot be in the asking pane.  The guard runs only when
    /// the descendant BFS found no bridge under the pane, and a bridge with a
    /// genuine edge to a process of the pane is exactly what that BFS finds.
    ///
    /// Every fresh bridge whose starter is NOT established stays counted, the
    /// one under `wslservice` first of all: see `bridge_launcher_in`.
    pub fn boot_window_bridges(max_age: std::time::Duration) -> BootWindowBridges {
        let Some(entries) = process_table(std::time::Duration::ZERO) else {
            return BootWindowBridges::default();
        };
        boot_window_bridges_in(&entries, max_age, &mut process_age, &mut |p| entries.creation_of(p))
    }

    /// The pure core of `boot_window_bridges`, over a given table and given
    /// clocks, so the sorting is unit testable on synthetic tables.  The
    /// first unattributed bridge ends the scan: it decides the guard.  Only a
    /// process with a bridge's name has its age read.
    fn boot_window_bridges_in(
        entries: &[ProcRowT],
        max_age: std::time::Duration,
        age_of: &mut dyn FnMut(u32) -> Option<std::time::Duration>,
        creation_of: super::proc_tree::CreationOf<'_>,
    ) -> BootWindowBridges {
        let mut found = BootWindowBridges::default();
        for (pid, ppid, name) in entries {
            if !is_system_wide_bridge_candidate(name) {
                continue;
            }
            let age = age_of(*pid);
            if !bridge_is_within_boot_window(name, age, max_age) {
                continue;
            }
            let age = age.unwrap_or_default();
            match bridge_launcher_in(entries, *pid, *ppid, &mut *creation_of) {
                Some(launcher) => {
                    found.launched.get_or_insert((*pid, launcher, age));
                }
                None => {
                    found.unattributed = Some((*pid, age));
                    break;
                }
            }
        }
        found
    }

    /// The live process that started the bridge `pid`, when that is
    /// established: `Some(parent pid)` only if the parent is still in the
    /// table, is not the WSL service, and the edge to it is genuine.
    ///
    ///   * Parent gone: nothing says who started the bridge.  Counted.
    ///   * Parent is `wslservice`: the shape the guard was written for, a
    ///     bridge the service starts for a launch that no parent link ties it
    ///     to.  Counted, on the name alone: the service runs as SYSTEM, so a
    ///     pane's server usually cannot read its creation time (measured,
    ///     `OpenProcess` fails from an unelevated process).
    ///   * Parent alive but created AFTER the bridge, or a creation time that
    ///     cannot be read: a recycled pid, or a process of another security
    ///     context.  `proc_tree::edge_is_genuine` follows no such edge
    ///     anywhere else, and neither does this.  Counted.
    ///   * Otherwise the parent started it.  Not counted.
    fn bridge_launcher_in(
        entries: &[ProcRowT],
        pid: u32,
        ppid: u32,
        creation_of: super::proc_tree::CreationOf<'_>,
    ) -> Option<u32> {
        if ppid == pid {
            return None;
        }
        let (_, _, parent_name) = entries.iter().find(|(p, _, _)| *p == ppid)?;
        if is_wsl_service_exe(parent_name) {
            return None;
        }
        super::proc_tree::edge_is_genuine(creation_of(ppid), creation_of(pid)).then_some(ppid)
    }

    /// The pure decision `recently_started_vt_bridge` applies per candidate,
    /// split out so the fresh-vs-stale discrimination is unit testable
    /// without needing a real `wsl.exe` on the machine running the suite.
    ///
    /// `age == None` means the creation time could not be read, which is NOT
    /// counted — see `recently_started_vt_bridge`.
    fn bridge_is_within_boot_window(
        name: &str,
        age: Option<std::time::Duration>,
        max_age: std::time::Duration,
    ) -> bool {
        is_system_wide_bridge_candidate(name) && matches!(age, Some(a) if a <= max_age)
    }

    /// True when the console holding `console_pids` contains a plain native
    /// application — a member that is not psmux itself, not console
    /// infrastructure, not a shell, and not a VT bridge (e.g. a foreground
    /// `ping.exe` under Git Bash).  Such a member is the legitimate recipient
    /// of conhost's PROCESSED_INPUT Ctrl+C conversion, so the router must
    /// NOT strip the flag then: stripping it silenced the ping interrupt
    /// (measured, issue #579 regression during the boot-window fix).  With
    /// only infrastructure/shells/bridges on the console, the conversion's
    /// sole victim is a shell waiting on a bridge launch, and stripping is
    /// what keeps a booting WSL alive.
    pub fn console_has_plain_native_app(console_pids: &[u32]) -> bool {
        let entries = match process_table(std::time::Duration::ZERO) {
            Some(t) => t,
            None => return false,
        };
        entries.iter().any(|(pid, _, name)| {
            console_pids.contains(pid) && {
                let stem = name.strip_suffix(".exe").unwrap_or(name.as_str());
                !matches!(stem, "psmux" | "tmux" | "pmux" | "conhost" | "openconsole")
                    && !is_shell_exe(name)
                    && !is_vt_bridge_exe(name)
            }
        })
    }

    /// True when any of the given PIDs names a VT bridge executable
    /// (wsl.exe, ssh.exe, ...).  Part of the Ctrl+C router's console-scoped
    /// guard (issue #579); see `console_broadcast_hits_bridge`.
    pub fn any_vt_bridge(pids: &[u32]) -> bool {
        let entries = match process_table(std::time::Duration::ZERO) {
            Some(t) => t,
            None => return false,
        };
        console_contains_vt_bridge(&entries, pids)
    }

    /// Mouse transport choice (issue #1024): a VT bridge counts only when it
    /// is both under the pane and on the pane's console.  One live walk
    /// answers both halves, and `console_pids` (which attaches to the pane
    /// console) runs only when the tree holds a bridge at all, so a pane with
    /// no ssh or wsl under it never pays for the attach.
    pub fn vt_bridge_on_pane_console(
        root_pid: u32,
        console_pids: impl FnOnce() -> Option<Vec<u32>>,
    ) -> bool {
        let entries = match process_table(std::time::Duration::ZERO) {
            Some(t) => t,
            None => return false,
        };
        if !tree_has_vt_bridge(&entries, root_pid, &mut |p| entries.creation_of(p)) {
            return false;
        }
        console_pids().is_some_and(|pids| console_contains_vt_bridge(&entries, &pids))
    }

    fn console_contains_vt_bridge(entries: &[ProcRowT], pids: &[u32]) -> bool {
        entries.iter().any(|(pid, _, name)| pids.contains(pid) && is_vt_bridge_exe(name))
    }

    /// Unix-family shells whose Windows builds are Cygwin/MSYS-based (Git
    /// Bash, MSYS2, Cygwin).  Their runtime reacts to a console CTRL_C_EVENT
    /// by delivering SIGINT to native child processes, which Cygwin
    /// implements as a hard kill — the lethal half of issue #491/#579.
    /// PowerShell/cmd are deliberately excluded: under them the broadcast is
    /// harmless to bridges and still needed to interrupt cooked console apps
    /// (ping, #346).
    fn is_unix_shell_exe(name: &str) -> bool {
        let stem = name.strip_suffix(".exe").unwrap_or(name);
        matches!(stem,
            "bash" | "sh" | "dash" | "zsh" | "fish"
            | "ksh" | "tcsh" | "csh" | "busybox"
        )
    }

    /// Issue #579: decide whether a CTRL_C_EVENT broadcast to the console
    /// holding `console_pids` is unsafe, i.e. can kill a VT bridge
    /// (wsl.exe, ssh.exe, ...).
    ///
    /// Two lethal shapes, both proven by reproduction:
    ///   (a) the bridge is itself on the console — the broadcast reaches it
    ///       directly and its default handler terminates it;
    ///   (b) a Cygwin/MSYS shell (Git Bash, MSYS2, Cygwin) is on the console.
    ///       Its runtime reacts to the broadcast by hard-killing the native
    ///       children its OWN bookkeeping tracks — including a backgrounded
    ///       `wsl.exe &` job.  This cannot be narrowed with a Windows
    ///       process-tree walk: the MSYS fork stub that spawned the native
    ///       child exits, leaving the child's Windows PPID pointing at a dead
    ///       PID, so no PPID-based descendant scan can see the bridge
    ///       (measured: the chain is intact seconds earlier and severed by
    ///       Ctrl+C time), while Cygwin's internal process table still
    ///       delivers the kill.
    ///
    /// A Cygwin shell needs no broadcast anyway: its pty line discipline turns
    /// the raw 0x03 the call site writes into SIGINT for its foreground
    /// process group, natives included — the same thing a plain mintty or
    /// conhost Git Bash session does, and all tmux ever delivers.
    ///
    /// Fresh snapshot for the same reason as `foreground_is_shell`: this runs
    /// on real user input, and a stale table could miss a just-launched
    /// bridge.
    pub fn console_broadcast_hits_bridge(console_pids: &[u32]) -> bool {
        let entries = match process_table(std::time::Duration::ZERO) {
            Some(t) => t,
            None => return false,
        };
        entries.iter().any(|(pid, _, name)| {
            console_pids.contains(pid) && (is_vt_bridge_exe(name) || is_unix_shell_exe(name))
        })
    }

    /// Issue #638: can a `GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0)` broadcast
    /// on the pane console actually REACH the process the Ctrl+C router
    /// classified as the pane's foreground?
    ///
    /// The router resolves the foreground by walking the pane's PPID tree down
    /// to its deepest leaf, but the broadcast is scoped to console MEMBERSHIP,
    /// and those two sets are not the same thing.  A non-shell application that
    /// hosts its own terminal (Neovim's `:terminal`, and any program that calls
    /// `CreatePseudoConsole` for a child) puts that child on a PRIVATE
    /// pseudoconsole.  The child is still a PPID descendant of the pane, so the
    /// leaf walk finds it and classifies it, yet it is not on the pane console,
    /// so the broadcast cannot be delivered to it.  What the broadcast reaches
    /// instead is every process that IS on the pane console, which includes the
    /// hosting application itself; its default handler terminates it (measured:
    /// `nvim --clean` + `:terminal` at an idle prompt dies with
    /// `Caught deadly signal 'SIGINT'`, 3 of 3 runs, with both `cmd.exe` and
    /// `pwsh` as `&shell`).
    ///
    /// So the rule is structural and names no application: signal only when the
    /// process that justified the signal is on the console that receives it.
    /// When it is not, the caller writes the raw 0x03 byte to the pane instead
    /// and lets the hosting application forward it down its own channel, which
    /// is all tmux ever does on Unix (it writes 0x03 to the pty and the line
    /// discipline signals the foreground process group of THAT pty only; it
    /// cannot signal the application hosting the pty).
    ///
    /// The load-bearing broadcast cases are preserved because in every one of
    /// them the classified process is a console member:
    ///   * bare shell prompt line-cancel (#338): the leaf walk falls back to
    ///     the pane root, which is on the pane console by construction, so
    ///     `foreground_leaf` is `None` there and this returns true.
    ///   * `ping` under the pane shell (#346): ping.exe is a plain console app
    ///     and is a member of the pane console.
    ///   * the WSL boot window (#579): the pane shell is childless, so again
    ///     `foreground_leaf` is `None` and the broadcast stays allowed.
    ///
    /// `None` (snapshot failure, or a root with no children) therefore means
    /// "allow", matching `foreground_is_shell`'s `unwrap_or(true)` default of
    /// preserving the established interrupt behaviour.
    pub fn broadcast_can_reach_foreground(
        root_pid: u32,
        foreground_leaf: Option<u32>,
        console_pids: &[u32],
    ) -> bool {
        match foreground_leaf {
            None => true,
            Some(leaf) => leaf == root_pid || console_pids.contains(&leaf),
        }
    }

    /// Diagnostic used by the Ctrl+C router's debug log: classify one console
    /// member the same way `console_broadcast_hits_bridge` does.
    pub fn classify_console_member(pid: u32) -> String {
        let entries = match process_table(std::time::Duration::ZERO) {
            Some(t) => t,
            None => return format!("{}: no-table", pid),
        };
        match entries.iter().find(|(p, _, _)| *p == pid) {
            Some((_, ppid, name)) => format!(
                "{}={} ppid={} bridge={} unix_shell={}",
                pid, name, ppid,
                is_vt_bridge_exe(name),
                is_unix_shell_exe(name),
            ),
            None => format!("{}: not-in-table", pid),
        }
    }

    /// Walk the process tree from `root_pid` and check if any descendant
    /// is a VT bridge process (wsl.exe, ssh.exe, etc.).
    /// This is used for mouse injection: VT bridge processes need VT mouse
    /// sequences written to the PTY master, not Win32 MOUSE_EVENT records.
    pub fn has_vt_bridge_descendant(root_pid: u32) -> bool {
        // ZERO max_age, same reasoning as foreground_is_shell: this picks the
        // mouse-injection transport for a real click, and its callers in
        // window_ops already keep their own 2s per-pane cache in front of it.
        let entries = match process_table(std::time::Duration::ZERO) {
            Some(t) => t,
            None => return false,
        };
        tree_has_vt_bridge(&entries, root_pid, &mut |p| entries.creation_of(p))
    }

    // Path is relative to src/platform/process_info/ — an inline module inside a
    // file-based module adds a directory level, so this needs one more `..` than
    // the equivalent declaration in src/server/helpers.rs.
    #[cfg(test)]
    #[path = "../../../tests-rs/test_proc_table_cache.rs"]
    mod tests_proc_table_cache;

    #[cfg(test)]
    #[path = "../../../tests-rs/test_mouse_bridge_console_scope.rs"]
    mod tests_mouse_bridge_console_scope;

    #[cfg(test)]
    #[path = "../../../tests-rs/test_issue579_any_vt_bridge.rs"]
    mod tests_issue579_any_vt_bridge;

    #[cfg(test)]
    #[path = "../../../tests-rs/test_proc_tree_pid_reuse.rs"]
    mod tests_proc_tree_pid_reuse;

    #[cfg(test)]
    #[path = "../../../tests-rs/test_ctrlc_bridge_recency.rs"]
    mod tests_ctrlc_bridge_recency;

    #[cfg(test)]
    #[path = "../../../tests-rs/test_ctrlc_bridge_launcher.rs"]
    mod tests_ctrlc_bridge_launcher;

    #[cfg(test)]
    #[path = "../../../tests-rs/test_issue638_nvim_terminal_ctrlc.rs"]
    mod tests_issue638_nvim_terminal_ctrlc;

    #[cfg(test)]
    #[path = "../../../tests-rs/test_issue807_wow64_cwd.rs"]
    mod tests_issue807_wow64_cwd;

    #[cfg(test)]
    #[path = "../../../tests-rs/test_dead_pid_name_lookup.rs"]
    mod tests_dead_pid_name_lookup;
}

#[cfg(not(windows))]
pub mod process_info {
    pub fn get_process_name(_pid: u32) -> Option<String> { None }
    pub fn get_process_name_or_snapshot(_pid: u32) -> Option<String> { None }
    pub struct LazyPin;
    pub fn pin_on_first_walk() -> LazyPin { LazyPin }
    pub fn get_process_cwd(_pid: u32) -> Option<String> { None }
    pub fn get_foreground_process_name(_pid: u32) -> Option<String> { None }
    pub fn process_table_stamp() -> Option<std::time::Instant> { None }
    pub fn get_deepest_foreground_process_name(_pid: u32) -> Option<String> { None }
    pub fn get_deepest_foreground_process_name_fresh(
        _pid: u32,
        _printed_since: &dyn Fn(std::time::Instant) -> bool,
    ) -> Option<String> { None }
    pub fn get_foreground_cwd(_pid: u32) -> Option<String> { None }
    pub fn get_foreground_cwd_fresh(
        _pid: u32,
        _printed_since: &dyn Fn(std::time::Instant) -> bool,
    ) -> Option<String> { None }
    pub struct QueryScope;
    pub fn query_scope() -> QueryScope { QueryScope }
    pub fn has_vt_bridge_descendant(_root_pid: u32) -> bool { false }
    pub fn vt_bridge_on_pane_console(
        _root_pid: u32,
        _console_pids: impl FnOnce() -> Option<Vec<u32>>,
    ) -> bool { false }
    pub fn tree_has_vt_bridge_cached(_root_pid: u32) -> bool { false }
    pub fn tree_has_vt_bridge_fresh(
        _root_pid: u32,
        _printed_since: &dyn Fn(std::time::Instant) -> bool,
    ) -> bool { false }
    pub fn foreground_is_shell(_root_pid: u32) -> Option<bool> { None }
    pub fn foreground_is_vt_bridge(_root_pid: u32) -> bool { false }
    pub fn foreground_leaf_pid(_root_pid: u32) -> Option<u32> { None }
    pub fn pid_in_pane_tree(_root_pid: u32, _pid: u32) -> bool { false }
}

// ─── UTF-16 Console Writer (Windows) ────────────────────────────────────
//
// On Windows, Rust's `Stdout::write()` uses `WriteFile` which sends raw
// bytes to the console.  The console interprets those bytes according to
// the *output code page* (typically 437 or 1252, **not** UTF-8).  Even
// after calling `SetConsoleOutputCP(65001)`, ConPTY has incomplete support
// for multi-byte UTF-8 sequences delivered through `WriteFile`, causing
// characters like ▶ (U+25B6, 3 bytes: E2 96 B6) to render as mojibake
// (e.g. `â¶`).
//
// The fix is to bypass `WriteFile` entirely and use `WriteConsoleW`, which
// accepts UTF-16 wide strings and renders them correctly regardless of
// the console codepage.  This wrapper converts incoming UTF-8 bytes to
// UTF-16 on the fly and writes them with `WriteConsoleW`.

/// A [`std::io::Write`] implementation that renders Unicode correctly on
/// Windows by converting UTF-8 → UTF-16 and calling `WriteConsoleW`.
///
/// Crucially, this buffers incomplete trailing UTF-8 sequences between
/// `write()` calls.  `write_all()` may split a buffer at any byte
/// boundary — including in the middle of a multi-byte character like
/// `▶` (U+25B6, bytes E2 96 B6).  Without buffering, each orphaned byte
/// would be emitted as a Latin-1 code point (`â`, `¶`), producing the
/// exact garbling the user sees.
#[cfg(windows)]
pub struct Utf16ConsoleWriter {
    handle: *mut std::ffi::c_void,
    /// True when stdout is NOT a console (a Cygwin/MSYS pty pipe under
    /// mintty, issue #474). `WriteConsoleW` fails with ERROR_INVALID_FUNCTION
    /// on a pipe handle; flush() writes raw UTF-8 via `WriteFile` instead so
    /// the byte stream reaches the terminal emulator on the other side.
    pipe_output: bool,
    /// Frame buffer: accumulates all `write()` output so that `flush()`
    /// can emit the complete frame as a single `WriteConsoleW` call.
    /// This eliminates the visible top-to-bottom "curtain" repaint that
    /// occurs when ratatui's many small per-cell writes are each sent to
    /// the console individually.
    frame_buf: Vec<u8>,
}

#[cfg(windows)]
unsafe impl Send for Utf16ConsoleWriter {}

#[cfg(windows)]
impl Utf16ConsoleWriter {
    pub fn new() -> Self {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetStdHandle(nStdHandle: u32) -> *mut std::ffi::c_void;
        }
        const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
        let handle = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        #[link(name = "kernel32")]
        extern "system" {
            fn GetConsoleMode(h: *mut std::ffi::c_void, mode: *mut u32) -> i32;
        }
        let mut mode: u32 = 0;
        let pipe_output = handle.is_null()
            || handle == (-1isize) as *mut std::ffi::c_void
            || unsafe { GetConsoleMode(handle, &mut mode) } == 0;
        // Pre-allocate ~128KB for the frame buffer — large enough for a
        // typical full-screen frame's escape sequences without reallocation.
        Self { handle, pipe_output, frame_buf: Vec::with_capacity(131072) }
    }

    /// Write raw UTF-8 bytes via `WriteFile` — the output path when stdout is
    /// a pipe (mintty / Cygwin pty) rather than a console.
    fn write_raw(&self, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn WriteFile(
                h: *mut std::ffi::c_void,
                buf: *const u8,
                len: u32,
                written: *mut u32,
                overlapped: *mut std::ffi::c_void,
            ) -> i32;
        }
        let mut total: usize = 0;
        while total < bytes.len() {
            let mut written: u32 = 0;
            let ok = unsafe {
                WriteFile(
                    self.handle,
                    bytes.as_ptr().add(total),
                    (bytes.len() - total) as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if written == 0 {
                break;
            }
            total += written as usize;
        }
        Ok(())
    }

    /// Write a valid UTF-8 string via `WriteConsoleW`.
    fn write_wide(&self, s: &str) -> std::io::Result<()> {
        if s.is_empty() {
            return Ok(());
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn WriteConsoleW(
                hConsoleOutput: *mut std::ffi::c_void,
                lpBuffer: *const u16,
                nNumberOfCharsToWrite: u32,
                lpNumberOfCharsWritten: *mut u32,
                lpReserved: *mut std::ffi::c_void,
            ) -> i32;
        }

        let wide: Vec<u16> = s.encode_utf16().collect();
        let mut total: u32 = 0;
        let len = wide.len() as u32;
        while total < len {
            let mut written: u32 = 0;
            let ok = unsafe {
                WriteConsoleW(
                    self.handle,
                    wide.as_ptr().add(total as usize),
                    len - total,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if written == 0 {
                break;
            }
            total += written;
        }
        Ok(())
    }
}

// ─── "Bold is bright" SGR restoration (issue #425) ──────────────────────────
//
// crossterm 0.29 serialises every one of the 16 basic ANSI colors as a
// 256-indexed sequence (`38;5;N` for foreground, `48;5;N` for background —
// see crossterm's `Colored` Display impl).  The 256-indexed form suppresses
// the outer terminal's "bold is bright" behaviour: a bare shell emitting
// `ESC[32;1m` reaches Windows Terminal as `ESC[32m`+`ESC[1m` and renders as
// *bright* green, but the same text routed through psmux reached WT as
// `ESC[38;5;2m`+`ESC[1m`, which WT renders as muted green with a heavier
// font.  Restoring the standard SGR codes (30-37/90-97 fg, 40-47/100-107 bg)
// for palette indices 0-15 makes psmux match a bare shell.

/// Global toggle for the "bold is bright" SGR rewrite (issue #425 option
/// `bold-is-bright`, default on).  The console writer is a detached singleton
/// with no access to `AppState`, so the option is mirrored into this atomic by
/// whichever process applies the option (config parse or `set-option`).  When
/// off, `flush()` skips the rewrite and passes crossterm's output through
/// untouched.
pub static BOLD_IS_BRIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Set the `bold-is-bright` rewrite toggle (cross-platform; only read by the
/// Windows console writer).
pub fn set_bold_is_bright(on: bool) {
    BOLD_IS_BRIGHT.store(on, std::sync::atomic::Ordering::Relaxed);
}

// ── Process priority (issue #608) ───────────────────────────────────────────
//
// Windows hands its foreground boost to whoever owns the foreground WINDOW.
// The psmux server owns no window at all, and the attach client draws inside a
// console window that the terminal host owns, so neither process is ever the
// one Windows decides to favour. On a box that is merely busy that costs
// nothing. On a heavily oversubscribed one it means the keystroke path queues
// behind every compute job on the machine, which is the lag reported in #608.
//
// tmux has no equivalent. It never calls setpriority or nice anywhere in its
// source, because on Linux the CFS scheduler already favours a process that
// spends its life blocked on a read: interactivity is inferred from the sleep
// pattern rather than granted to a window. This knob is therefore a Windows
// specific extension, not a tmux parity item.

/// Priority class psmux's own processes run at unless something overrides it.
pub const DEFAULT_PRIORITY: &str = "above-normal";

/// The values `priority` and `PSMUX_PRIORITY` accept, in the order shown to a
/// user who got one wrong.
pub const PRIORITY_VALUES: &[&str] = &["normal", "above-normal", "high"];

const NORMAL_PRIORITY_CLASS: u32 = 0x0000_0020;
const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;
const HIGH_PRIORITY_CLASS: u32 = 0x0000_0080;

/// Canonical spelling of an accepted priority value, or `None` if it is not one.
///
/// Deliberately narrow. `realtime` is not offered at any spelling: it outranks
/// most of the kernel's own threads and a wedged psmux at that class can make a
/// machine unusable. `idle` and `below-normal` are not offered either, because
/// they would make the reported symptom worse rather than better.
pub fn normalize_priority(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "normal" => Some("normal"),
        "above-normal" | "above_normal" | "abovenormal" => Some("above-normal"),
        "high" => Some("high"),
        _ => None,
    }
}

fn priority_class(value: &str) -> Option<u32> {
    match normalize_priority(value)? {
        "normal" => Some(NORMAL_PRIORITY_CLASS),
        "above-normal" => Some(ABOVE_NORMAL_PRIORITY_CLASS),
        "high" => Some(HIGH_PRIORITY_CLASS),
        _ => None,
    }
}

/// `PSMUX_PRIORITY` as a canonical value, or `None` when it is unset, empty or
/// unusable. Silent: the one place that warns about a bad value is startup.
pub fn env_priority() -> Option<&'static str> {
    let raw = std::env::var("PSMUX_PRIORITY").ok()?;
    if raw.trim().is_empty() {
        return None;
    }
    normalize_priority(&raw)
}

/// Resolve the class this process should run at.
///
/// `PSMUX_PRIORITY` outranks the `priority` option, so a user can climb out of
/// a bad configured value from the shell they start psmux in without editing a
/// config file. `warn` is for the startup call only: the option arms re-resolve
/// on every `set -g priority` and must not print on each one.
pub fn resolve_priority(from_option: Option<&str>, warn: bool) -> String {
    if let Ok(raw) = std::env::var("PSMUX_PRIORITY") {
        if !raw.trim().is_empty() {
            match normalize_priority(&raw) {
                Some(v) => return v.to_string(),
                None if warn => eprintln!(
                    "psmux: PSMUX_PRIORITY: unknown value '{}' (expected {}); ignoring it",
                    raw.trim(),
                    PRIORITY_VALUES.join(", ")
                ),
                None => {}
            }
        }
    }
    from_option
        .and_then(normalize_priority)
        .unwrap_or(DEFAULT_PRIORITY)
        .to_string()
}

/// The class a claiming client wants its server to end up at, resolved under
/// the documented precedence (env, then the `priority` option in the config
/// file, then the default).
///
/// This exists so `claim-session -p <value>` is built the same way at all three
/// send sites (#608). The resolution happens on the CLIENT because that is the
/// only process that can see the user's shell environment: a warm standby was
/// spawned by an earlier server generation and inherits ITS environment, never
/// the claimant's.
pub fn claim_priority_arg() -> String {
    resolve_priority(crate::config::priority_from_config().as_deref(), false)
}

/// Set THIS process's priority class. Never raises pane children: a Windows
/// child created without an explicit class flag gets NORMAL_PRIORITY_CLASS
/// unless its creator is idle or below-normal, so the shells and programs psmux
/// spawns stay where the user expects them.
///
/// Fail open. A refused SetPriorityClass (a restricted token, a job object that
/// caps the class) returns false and is otherwise ignored, because losing a few
/// milliseconds of scheduling is never a reason to refuse to start.
#[cfg(windows)]
pub fn set_process_priority(value: &str) -> bool {
    let Some(class) = priority_class(value) else {
        return false;
    };
    #[link(name = "kernel32")]
    extern "system" {
        // *mut c_void to match the other GetCurrentProcess declaration in the
        // crate (src/paths.rs); a second shape trips clashing_extern_declarations.
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn SetPriorityClass(handle: *mut std::ffi::c_void, class: u32) -> i32;
    }
    unsafe { SetPriorityClass(GetCurrentProcess(), class) != 0 }
}

#[cfg(not(windows))]
pub fn set_process_priority(value: &str) -> bool {
    priority_class(value).is_some()
}

/// This process's current class as one of the accepted names, or `None` when it
/// is something psmux never sets. Used by the tests and by `#{priority}`-style
/// introspection rather than by the runtime itself.
#[cfg(windows)]
pub fn current_process_priority() -> Option<&'static str> {
    #[link(name = "kernel32")]
    extern "system" {
        // *mut c_void to match the other GetCurrentProcess declaration in the
        // crate (src/paths.rs); a second shape trips clashing_extern_declarations.
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn GetPriorityClass(handle: *mut std::ffi::c_void) -> u32;
    }
    let class = unsafe { GetPriorityClass(GetCurrentProcess()) };
    match class {
        NORMAL_PRIORITY_CLASS => Some("normal"),
        ABOVE_NORMAL_PRIORITY_CLASS => Some("above-normal"),
        HIGH_PRIORITY_CLASS => Some("high"),
        _ => None,
    }
}

#[cfg(not(windows))]
pub fn current_process_priority() -> Option<&'static str> {
    None
}

const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

/// Whether a pane's shell is one nobody is using yet: a spare in the warm
/// pool, or any pane of an unclaimed standby server. Such a shell is booting
/// for a creation that may come seconds from now, or never.
pub fn shell_is_speculative(is_spare: bool, server_is_standby: bool) -> bool {
    is_spare || server_is_standby
}

/// Whether a pool spare is still speculative: outside a surge always, and
/// inside one when psmux commands are creating the panes
/// (`spare_boot::surge_below`).
///
/// While the pool surges somebody is creating panes in a run, so the next
/// spare is wanted within a few hundred milliseconds. For an attached
/// client's key bindings the surge boots at the class of the panes it is
/// racing for, as it always did (#661). For a script running `psmux
/// new-window` that class took every processor of a small machine from the
/// command it had just run, so there the surge boots below normal and a
/// spare claimed while booting keeps the class until its prompt shows. See
/// `crate::spare_boot` for the measurements.
pub fn spare_is_speculative(pool_is_surging: bool) -> bool {
    spare_class_is_speculative(pool_is_surging, crate::spare_boot::surge_below())
}

/// [`spare_is_speculative`] for a given surge class.
pub fn spare_class_is_speculative(pool_is_surging: bool, surge_below: bool) -> bool {
    !pool_is_surging || surge_below
}

/// The class a pane's shell runs at.
///
/// A speculative shell boots BELOW the user's own work. Booting a pwsh costs
/// about a second of CPU, and one claim starts four of them at once (two
/// refills, the replacement standby's window and its spare), so at the same
/// class they took every core of a four core machine for a second or more and
/// starved whatever the user was doing: the CLI that had just claimed, the
/// terminal reading its reply, the next split. Below normal they only take
/// what nobody else wants.
///
/// A shell somebody is using gets NORMAL_PRIORITY_CLASS, which is exactly the
/// class a cold spawned pane has: a child created without a class flag gets
/// NORMAL unless its creator is idle or below normal, and psmux never runs
/// below normal itself (see `normalize_priority`).
pub fn shell_priority_class(speculative: bool) -> u32 {
    if speculative {
        BELOW_NORMAL_PRIORITY_CLASS
    } else {
        NORMAL_PRIORITY_CLASS
    }
}

/// Put a pane's shell at the class `shell_priority_class` gives it. Fail open:
/// a process that is gone or cannot be opened keeps whatever class it has.
#[cfg(windows)]
pub fn set_shell_priority(pid: u32, speculative: bool) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> isize;
        fn SetPriorityClass(handle: *mut std::ffi::c_void, class: u32) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }
    const PROCESS_SET_INFORMATION: u32 = 0x0200;
    unsafe {
        let h = OpenProcess(PROCESS_SET_INFORMATION, 0, pid);
        if h == 0 {
            return false;
        }
        let ok = SetPriorityClass(h as *mut std::ffi::c_void, shell_priority_class(speculative)) != 0;
        CloseHandle(h);
        ok
    }
}

#[cfg(not(windows))]
pub fn set_shell_priority(_pid: u32, _speculative: bool) -> bool {
    false
}

/// The class of a running process, or `None` when it cannot be read.
#[cfg(windows)]
fn priority_class_of(pid: u32) -> Option<u32> {
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> isize;
        fn GetPriorityClass(handle: *mut std::ffi::c_void) -> u32;
        fn CloseHandle(handle: isize) -> i32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h == 0 {
            return None;
        }
        let c = GetPriorityClass(h as *mut std::ffi::c_void);
        CloseHandle(h);
        if c == 0 { None } else { Some(c) }
    }
}

/// Which of a shell's descendants to put back at the cold spawn class when the
/// shell is handed out: those still at the speculative class. A process the
/// shell started while it was booting inherited that class from it; anything
/// at another class chose it and is left alone.
pub fn descendant_needs_raise(class: Option<u32>) -> bool {
    class == Some(shell_priority_class(true))
}

/// A speculative shell is somebody's pane now. The shell itself goes back to
/// the cold spawn class at once; whatever it started while it was booting (a
/// profile's background job, an agent) inherited the speculative class and is
/// raised too, on a thread of its own because finding it takes a process
/// table snapshot and this runs on the server loop.
pub fn foreground_shell_tree(pid: u32) {
    #[cfg(windows)]
    {
        // A shell spawned for its pane (a cold boot) was never lowered: no
        // class change and no process table walk for it.
        if !descendant_needs_raise(priority_class_of(pid)) {
            return;
        }
        set_shell_priority(pid, false);
        let _ = std::thread::Builder::new()
            .name("psmux-shell-priority".into())
            .spawn(move || {
                for d in process_kill::descendant_pids(pid) {
                    if descendant_needs_raise(priority_class_of(d)) {
                        set_shell_priority(d, false);
                    }
                }
            });
    }
    #[cfg(not(windows))]
    let _ = pid;
}

#[cfg(test)]
#[path = "../tests-rs/test_warm_shell_priority.rs"]
mod tests_warm_shell_priority;

/// Returns true when an SGR parameter list contains only ASCII digits and
/// `;` separators (the shape crossterm emits).  Anything else (`:` subparams,
/// private markers) is left untouched.
#[cfg(windows)]
fn sgr_params_simple(params: &[u8]) -> bool {
    params.iter().all(|&c| c.is_ascii_digit() || c == b';')
}

/// Parse a short decimal token (0-999) into a u16, rejecting empty/oversized.
#[cfg(windows)]
fn parse_dec_u16(t: &[u8]) -> Option<u16> {
    if t.is_empty() || t.len() > 3 {
        return None;
    }
    let mut v: u16 = 0;
    for &c in t {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v * 10 + (c - b'0') as u16;
    }
    Some(v)
}

/// Append the decimal representation of `v` to `out` without allocating.
#[cfg(windows)]
fn push_dec_u16(out: &mut Vec<u8>, mut v: u16) {
    if v == 0 {
        out.push(b'0');
        return;
    }
    let mut buf = [0u8; 5];
    let mut i = buf.len();
    while v > 0 {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    out.extend_from_slice(&buf[i..]);
}

/// Rewrite the parameter list of a single SGR sequence, converting
/// `38;5;N`/`48;5;N` (N <= 15) into the standard basic/bright color codes.
/// Truecolor (`38;2;r;g;b`), 256-indexed N >= 16, and underline color
/// (`58;...`) are copied through verbatim.
#[cfg(windows)]
fn rewrite_sgr_params(params: &[u8], out: &mut Vec<u8>) {
    let tokens: Vec<&[u8]> = params.split(|&c| c == b';').collect();
    let mut first = true;
    let push = |tok: &[u8], out: &mut Vec<u8>, first: &mut bool| {
        if !*first {
            out.push(b';');
        }
        out.extend_from_slice(tok);
        *first = false;
    };
    let mut k = 0;
    while k < tokens.len() {
        let t = tokens[k];
        // fg/bg 256-indexed: 38;5;N / 48;5;N
        if (t == b"38" || t == b"48") && k + 2 < tokens.len() && tokens[k + 1] == b"5" {
            if let Some(n) = parse_dec_u16(tokens[k + 2]) {
                if n < 16 {
                    let code = if t == b"38" {
                        if n < 8 { 30 + n } else { 90 + (n - 8) }
                    } else if n < 8 {
                        40 + n
                    } else {
                        100 + (n - 8)
                    };
                    if !first {
                        out.push(b';');
                    }
                    push_dec_u16(out, code);
                    first = false;
                    k += 3;
                    continue;
                }
            }
            // N >= 16 or unparsable — copy the three tokens verbatim.
            push(tokens[k], out, &mut first);
            push(tokens[k + 1], out, &mut first);
            push(tokens[k + 2], out, &mut first);
            k += 3;
            continue;
        }
        // fg/bg/underline truecolor: 38;2;r;g;b — skip past all 5 tokens.
        if (t == b"38" || t == b"48" || t == b"58") && k + 1 < tokens.len() && tokens[k + 1] == b"2" {
            let end = (k + 5).min(tokens.len());
            for m in k..end {
                push(tokens[m], out, &mut first);
            }
            k = end;
            continue;
        }
        // underline 256-indexed: 58;5;N — leave untouched, skip 3 tokens.
        if t == b"58" && k + 2 < tokens.len() && tokens[k + 1] == b"5" {
            for m in k..k + 3 {
                push(tokens[m], out, &mut first);
            }
            k += 3;
            continue;
        }
        push(t, out, &mut first);
        k += 1;
    }
}

/// Scan `buf`, copying it into `out` while rewriting the basic-color SGR
/// sequences (see [`rewrite_sgr_params`]).  Only complete escape sequences
/// are processed; a trailing incomplete `ESC[...` (or lone `ESC`) is left
/// unconsumed so the caller can defer it to the next flush.  Returns the
/// number of input bytes consumed into `out`.
#[cfg(windows)]
fn rewrite_sgr_basic_colors(buf: &[u8], out: &mut Vec<u8>) -> usize {
    let n = buf.len();
    let mut i = 0;
    while i < n {
        let b = buf[i];
        if b == 0x1B {
            if i + 1 >= n {
                return i; // lone trailing ESC — defer
            }
            if buf[i + 1] == b'[' {
                // CSI: scan for the final byte in 0x40..=0x7E.
                let mut j = i + 2;
                while j < n && !(0x40..=0x7E).contains(&buf[j]) {
                    j += 1;
                }
                if j >= n {
                    return i; // incomplete CSI — defer
                }
                let final_byte = buf[j];
                let params = &buf[i + 2..j];
                if final_byte == b'm' && sgr_params_simple(params) {
                    out.extend_from_slice(b"\x1b[");
                    rewrite_sgr_params(params, out);
                    out.push(b'm');
                } else {
                    out.extend_from_slice(&buf[i..=j]);
                }
                i = j + 1;
                continue;
            }
            // Non-CSI escape (OSC/DCS/etc.): copy the ESC and continue.  Its
            // payload is copied verbatim byte-by-byte and never matched as a
            // CSI, so any embedded "38;5;" text is left untouched.
            out.push(b);
            i += 1;
            continue;
        }
        out.push(b);
        i += 1;
    }
    n
}

#[cfg(windows)]
impl std::io::Write for Utf16ConsoleWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // Append to the frame buffer — actual console output is deferred
        // until flush(), so all of ratatui's per-cell writes within a
        // single draw() call are batched into one atomic WriteConsoleW.
        self.frame_buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.frame_buf.is_empty() {
            return Ok(());
        }

        // Restore standard SGR codes for the 16 basic ANSI colors so the
        // outer terminal's "bold is bright" rendering works (issue #425).
        // Only pay the rewrite cost when a candidate `8;5;` token is present
        // (covers both `38;5;` and `48;5;`); otherwise the buffer is used
        // as-is.  `deferred` holds a trailing incomplete escape sequence to
        // carry to the next flush (empty in the common case).
        let needs_rewrite = BOLD_IS_BRIGHT.load(std::sync::atomic::Ordering::Relaxed)
            && self.frame_buf.windows(4).any(|w| w == b"8;5;");
        let mut rewritten: Vec<u8> = Vec::new();
        let (processed, deferred): (&[u8], &[u8]) = if needs_rewrite {
            rewritten.reserve(self.frame_buf.len() + 16);
            let consumed = rewrite_sgr_basic_colors(&self.frame_buf, &mut rewritten);
            (&rewritten[..], &self.frame_buf[consumed..])
        } else {
            (&self.frame_buf[..], &[][..])
        };

        // Convert the buffered UTF-8 to a valid string, handling any
        // incomplete trailing multi-byte sequence.
        let (valid, remainder) = match std::str::from_utf8(processed) {
            Ok(s) => (s.len(), 0),
            Err(e) => {
                let valid_end = e.valid_up_to();
                // If error_len is None, trailing bytes are an incomplete
                // sequence — they'll be completed by the next write.
                // If it's Some, those bytes are genuinely invalid — skip.
                let skip = e.error_len().unwrap_or(0);
                (valid_end, processed.len() - valid_end - skip)
            }
        };

        if valid > 0 {
            if self.pipe_output {
                // Pipe (Cygwin pty) output: the terminal on the other side
                // consumes raw UTF-8; WriteConsoleW would fail on this handle.
                self.write_raw(&processed[..valid])?;
            } else {
                // Safety: we just validated this range is valid UTF-8.
                let s = unsafe { std::str::from_utf8_unchecked(&processed[..valid]) };
                self.write_wide(s)?;
            }
        }

        // Rebuild the frame buffer: any pending UTF-8 tail first, then the
        // deferred incomplete escape sequence.
        let utf8_tail_start = processed.len() - remainder;
        let mut next = Vec::with_capacity(remainder + deferred.len());
        if remainder > 0 {
            next.extend_from_slice(&processed[utf8_tail_start..]);
        }
        next.extend_from_slice(deferred);
        self.frame_buf = next;

        Ok(())
    }
}

/// Platform-independent writer type for the TUI backend.
///
/// On Windows this uses [`Utf16ConsoleWriter`] (WriteConsoleW) so that
/// multi-byte UTF-8 characters render correctly.  On other platforms it
/// is simply [`std::io::Stdout`].
#[cfg(windows)]
pub type PsmuxWriter = Utf16ConsoleWriter;
#[cfg(not(windows))]
pub type PsmuxWriter = std::io::Stdout;

/// Create a new [`PsmuxWriter`].
pub fn create_writer() -> PsmuxWriter {
    #[cfg(windows)]
    { Utf16ConsoleWriter::new() }
    #[cfg(not(windows))]
    { std::io::stdout() }
}

#[cfg(all(test, windows))]
mod bold_is_bright_tests {
    // Issue #425: crossterm serialises the 16 basic colors as 256-indexed
    // `38;5;N`, which suppresses the outer terminal's "bold is bright".  These
    // tests lock in the byte-level rewrite that restores the standard codes.
    use super::{rewrite_sgr_basic_colors, rewrite_sgr_params};

    fn rewrite(input: &str) -> String {
        let mut out = Vec::new();
        let consumed = rewrite_sgr_basic_colors(input.as_bytes(), &mut out);
        assert_eq!(consumed, input.len(), "expected full consumption");
        String::from_utf8(out).unwrap()
    }

    fn params(input: &str) -> String {
        let mut out = Vec::new();
        rewrite_sgr_params(input.as_bytes(), &mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn basic_fg_becomes_standard() {
        // 38;5;0..7 -> 30..37
        for n in 0u8..8 {
            assert_eq!(params(&format!("38;5;{n}")), format!("{}", 30 + n));
        }
        // 38;5;8..15 -> 90..97
        for n in 8u8..16 {
            assert_eq!(params(&format!("38;5;{n}")), format!("{}", 90 + (n - 8)));
        }
    }

    #[test]
    fn basic_bg_becomes_standard() {
        for n in 0u8..8 {
            assert_eq!(params(&format!("48;5;{n}")), format!("{}", 40 + n));
        }
        for n in 8u8..16 {
            assert_eq!(params(&format!("48;5;{n}")), format!("{}", 100 + (n - 8)));
        }
    }

    #[test]
    fn green_bold_matches_bare_shell() {
        // The exact issue scenario: crossterm emits fg then bold as separate
        // SGRs.  After rewrite the green must be the standard `32` so WT
        // brightens it, and the bold `1` must survive.
        assert_eq!(rewrite("\x1b[38;5;2m\x1b[1m"), "\x1b[32m\x1b[1m");
        // Combined form (color + bold in one SGR) is handled too.
        assert_eq!(params("38;5;2;1"), "32;1");
    }

    #[test]
    fn indexed_over_15_preserved() {
        assert_eq!(params("38;5;240"), "38;5;240");
        assert_eq!(params("48;5;250"), "48;5;250");
        assert_eq!(params("38;5;16"), "38;5;16");
    }

    #[test]
    fn truecolor_preserved() {
        assert_eq!(params("38;2;255;0;0"), "38;2;255;0;0");
        assert_eq!(params("48;2;1;2;3"), "48;2;1;2;3");
        // A blue channel equal to "5" must not be misread as the 256 selector.
        assert_eq!(params("38;2;5;5;5"), "38;2;5;5;5");
    }

    #[test]
    fn underline_color_untouched() {
        assert_eq!(params("58;5;2"), "58;5;2");
        assert_eq!(params("58;2;1;2;3"), "58;2;1;2;3");
    }

    #[test]
    fn already_standard_and_attrs_untouched() {
        assert_eq!(params("32"), "32");
        assert_eq!(params("1"), "1");
        assert_eq!(params("0"), "0");
        assert_eq!(params("32;1;4"), "32;1;4");
        assert_eq!(params(""), "");
    }

    #[test]
    fn non_sgr_sequences_and_text_preserved() {
        // Cursor move ends in 'H', not 'm' — leave alone.
        assert_eq!(rewrite("\x1b[10;20H"), "\x1b[10;20H");
        // Private CSI (show cursor) untouched.
        assert_eq!(rewrite("\x1b[?25h"), "\x1b[?25h");
        // OSC payload containing "38;5;" text must not be rewritten.
        assert_eq!(rewrite("\x1b]0;38;5;2\x07"), "\x1b]0;38;5;2\x07");
        // Plain text passes through.
        assert_eq!(rewrite("hello \x1b[38;5;1mred\x1b[0m"), "hello \x1b[31mred\x1b[0m");
    }

    #[test]
    fn incomplete_trailing_escape_deferred() {
        // A split CSI at the buffer end is left unconsumed for the next flush.
        let input = b"ok\x1b[38;5";
        let mut out = Vec::new();
        let consumed = rewrite_sgr_basic_colors(input, &mut out);
        assert_eq!(consumed, 2, "should defer from the ESC");
        assert_eq!(out, b"ok");
        // Lone trailing ESC deferred too.
        let mut out2 = Vec::new();
        assert_eq!(rewrite_sgr_basic_colors(b"hi\x1b", &mut out2), 2);
        assert_eq!(out2, b"hi");
    }
}

// ---------------------------------------------------------------------------
// Win32 System Caret — Accessibility / Speech-to-Text support
// ---------------------------------------------------------------------------
// Speech-to-text tools like Wispr Flow use GetGUIThreadInfo() to locate the
// system caret.  When psmux enters raw mode + alternate screen, the default
// console caret is hidden and accessibility tools lose track of the text
// insertion point.
//
// By creating a Win32 caret on the console window and updating its position
// every frame, accessibility tools can detect the active text input context
// and inject transcribed text.
//
// These functions are safe to call on all platforms; non-Windows builds are
// no-ops.  SSH sessions should skip calling these (no local console window).
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub mod caret {
    use std::sync::atomic::{AtomicBool, Ordering};

    static CARET_CREATED: AtomicBool = AtomicBool::new(false);

    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleWindow() -> isize;
        fn GetCurrentConsoleFontEx(
            hConsoleOutput: *mut std::ffi::c_void,
            bMaximumWindow: i32,
            lpConsoleCurrentFontEx: *mut CONSOLE_FONT_INFOEX,
        ) -> i32;
        fn GetStdHandle(nStdHandle: u32) -> *mut std::ffi::c_void;
    }

    #[link(name = "user32")]
    extern "system" {
        fn CreateCaret(hWnd: isize, hBitmap: isize, nWidth: i32, nHeight: i32) -> i32;
        fn SetCaretPos(x: i32, y: i32) -> i32;
        fn ShowCaret(hWnd: isize) -> i32;
        fn DestroyCaret() -> i32;
    }

    #[repr(C)]
    #[allow(non_snake_case)]
    struct CONSOLE_FONT_INFOEX {
        cbSize: u32,
        nFont: u32,
        dwFontSize_X: i16,
        dwFontSize_Y: i16,
        FontFamily: u32,
        FontWeight: u32,
        FaceName: [u16; 32],
    }

    /// Query the current console font cell size in pixels.
    /// Returns (cell_width, cell_height).  Falls back to (8, 16) on failure.
    fn console_cell_size() -> (i32, i32) {
        const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
        unsafe {
            let handle = GetStdHandle(STD_OUTPUT_HANDLE);
            if handle.is_null() || handle == (-1isize) as *mut std::ffi::c_void {
                return (8, 16);
            }
            let mut info: CONSOLE_FONT_INFOEX = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<CONSOLE_FONT_INFOEX>() as u32;
            if GetCurrentConsoleFontEx(handle, 0, &mut info) != 0 {
                let w = if info.dwFontSize_X > 0 { info.dwFontSize_X as i32 } else { 8 };
                let h = if info.dwFontSize_Y > 0 { info.dwFontSize_Y as i32 } else { 16 };
                (w, h)
            } else {
                (8, 16)
            }
        }
    }

    /// Create the system caret on the console window (if not already created)
    /// and update its position to the given terminal cell coordinates.
    ///
    /// `col` and `row` are 0-based terminal cell coordinates (the same values
    /// used for VT CUP positioning).
    pub fn update(col: u16, row: u16) {
        unsafe {
            let hwnd = GetConsoleWindow();
            if hwnd == 0 {
                return;
            }
            if !CARET_CREATED.load(Ordering::Relaxed) {
                let (cw, ch) = console_cell_size();
                if CreateCaret(hwnd, 0, cw.max(1), ch.max(1)) != 0 {
                    CARET_CREATED.store(true, Ordering::Relaxed);
                    ShowCaret(hwnd);
                }
            }
            let (cw, ch) = console_cell_size();
            SetCaretPos(col as i32 * cw, row as i32 * ch);
        }
    }

    /// Hide and destroy the system caret.  Call on exit.
    pub fn destroy() {
        if CARET_CREATED.swap(false, Ordering::Relaxed) {
            unsafe { DestroyCaret(); }
        }
    }
}

#[cfg(not(windows))]
pub mod caret {
    pub fn update(_col: u16, _row: u16) {}
    pub fn destroy() {}
}

/// Ctrl+Wheel font zoom for the hosting Windows Terminal.
///
/// While an app has VT mouse reporting on, Windows Terminal sends Ctrl+Wheel
/// to the app as a mouse event instead of zooming (`_canSendVTMouseInput` only
/// lets Shift bypass it), and psmux always has mouse reporting on.  There is no
/// VT sequence that changes the font size, so the zoom is handed back as the
/// key Windows Terminal binds to the same action by default:
///
/// ```text
///   { "keys": "ctrl+numpad_plus",  "id": "Terminal.IncreaseFontSize" }   delta  1
///   { "keys": "ctrl+numpad_minus", "id": "Terminal.DecreaseFontSize" }   delta -1
/// ```
///
/// Its own wheel zoom also moves the size by 1 per notch.  The numpad keys are
/// used instead of `ctrl+plus` / `ctrl+minus` because their virtual keys do not
/// depend on the keyboard layout.
pub mod terminal_zoom {
    use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};

    /// The zoom a wheel event asks for: `Some(true)` in, `Some(false)` out,
    /// `None` for every event that keeps its old meaning.  Only a wheel notch
    /// with exactly Ctrl held counts: Ctrl+Alt is also how AltGr arrives, and
    /// Ctrl+Shift is Windows Terminal's opacity gesture, so both stay scrolls.
    pub fn wheel_zoom_direction(me: &MouseEvent) -> Option<bool> {
        if me.modifiers != KeyModifiers::CONTROL {
            return None;
        }
        match me.kind {
            MouseEventKind::ScrollUp => Some(true),
            MouseEventKind::ScrollDown => Some(false),
            _ => None,
        }
    }

    pub use imp::request;

    /// The `settings.json` of the Windows Terminal running from `exe`: a
    /// portable install keeps it beside the executable, the Store and Preview
    /// packages in their package folder, and an unpackaged install under
    /// `%LOCALAPPDATA%\Microsoft\Windows Terminal`.
    pub fn wt_settings_path(exe: &std::path::Path, local_app_data: &std::path::Path) -> std::path::PathBuf {
        let dir = exe.parent().unwrap_or(exe);
        if dir.join(".portable").exists() {
            return dir.join("settings").join("settings.json");
        }
        let exe_lower = exe.to_string_lossy().to_ascii_lowercase();
        let package = if exe_lower.contains("\\microsoft.windowsterminalpreview_") {
            Some("Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe")
        } else if exe_lower.contains("\\microsoft.windowsterminal_") {
            Some("Microsoft.WindowsTerminal_8wekyb3d8bbwe")
        } else {
            None
        };
        match package {
            Some(p) => local_app_data.join("Packages").join(p).join("LocalState").join("settings.json"),
            None => local_app_data.join("Microsoft").join("Windows Terminal").join("settings.json"),
        }
    }

    /// Whether a Windows Terminal `settings.json` leaves Ctrl+Wheel zoom on.
    /// Windows Terminal zooms on Ctrl+Wheel unless the user sets
    /// `"experimental.scrollToZoom": false` (measured on 1.24: a settings file
    /// without the key zooms), so only an explicit `false` turns it off.  The
    /// opt in is psmux's own `ctrl-wheel-zoom` option; this only respects a
    /// user who switched the terminal's wheel zoom off.
    pub fn scroll_to_zoom_enabled(settings: &str) -> bool {
        scroll_to_zoom_setting(settings) != Some(false)
    }

    /// The value of `"experimental.scrollToZoom"` in a Windows Terminal
    /// `settings.json`, or `None` when the key is absent.  The file is JSON
    /// with comments, so comments outside strings are dropped before looking
    /// for the key.
    pub fn scroll_to_zoom_setting(settings: &str) -> Option<bool> {
        let mut text = String::with_capacity(settings.len());
        let mut chars = settings.chars().peekable();
        let mut in_str = false;
        while let Some(c) = chars.next() {
            if in_str {
                text.push(c);
                if c == '\\' {
                    if let Some(n) = chars.next() { text.push(n); }
                } else if c == '"' {
                    in_str = false;
                }
            } else if c == '/' && chars.peek() == Some(&'/') {
                while chars.peek().map_or(false, |&n| n != '\n') {
                    chars.next();
                }
            } else if c == '/' && chars.peek() == Some(&'*') {
                chars.next();
                let mut prev = '\0';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' { break; }
                    prev = n;
                }
                text.push(' ');
            } else {
                if c == '"' { in_str = true; }
                text.push(c);
            }
        }
        const KEY: &str = "\"experimental.scrollToZoom\"";
        let mut value = None;
        let mut rest = text.as_str();
        while let Some(i) = rest.find(KEY) {
            rest = &rest[i + KEY.len()..];
            if let Some(v) = rest.trim_start().strip_prefix(':') {
                // The last occurrence wins, as for a repeated JSON key.
                let v = v.trim_start();
                if v.starts_with("true") {
                    value = Some(true);
                } else if v.starts_with("false") {
                    value = Some(false);
                }
            }
        }
        value
    }

    #[cfg(not(windows))]
    mod imp {
        pub fn request(_zoom_in: bool) -> bool { false }
    }

    #[cfg(windows)]
    mod imp {
        #[link(name = "user32")]
        extern "system" {
            fn GetForegroundWindow() -> isize;
            fn GetClassNameW(hWnd: isize, lpClassName: *mut u16, nMaxCount: i32) -> i32;
            fn GetAncestor(hwnd: isize, gaFlags: u32) -> isize;
            fn GetAsyncKeyState(vKey: i32) -> i16;
            fn MapVirtualKeyW(uCode: u32, uMapType: u32) -> u32;
            fn keybd_event(bVk: u8, bScan: u8, dwFlags: u32, dwExtraInfo: usize);
            fn GetWindowThreadProcessId(hWnd: isize, lpdwProcessId: *mut u32) -> u32;
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetConsoleWindow() -> isize;
            fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> isize;
            fn QueryFullProcessImageNameW(hProcess: isize, dwFlags: u32, lpExeName: *mut u16, lpdwSize: *mut u32) -> i32;
            fn CloseHandle(hObject: isize) -> i32;
        }

        const WT_WINDOW_CLASS: &str = "CASCADIA_HOSTING_WINDOW_CLASS";
        const GA_ROOTOWNER: u32 = 3;
        const KEYEVENTF_KEYUP: u32 = 0x0002;
        const VK_CONTROL: u8 = 0x11;
        const VK_ADD: u8 = 0x6B;
        const VK_SUBTRACT: u8 = 0x6D;
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

        /// Whether the foreground window is the Windows Terminal hosting this
        /// client.  The pseudo console window is owned by its terminal window on
        /// current Windows Terminal builds, and that link is required: without
        /// it the foreground terminal could be another Windows Terminal window
        /// (the wheel reaches an unfocused window under the pointer), and the
        /// synthesized zoom key would land there.  Returns that window.
        fn hosting_terminal_foreground() -> Option<isize> {
            // A client reached over SSH must never type into the local desktop.
            if std::env::var_os("WT_SESSION").is_none()
                || std::env::var_os("SSH_CONNECTION").is_some()
                || std::env::var_os("SSH_CLIENT").is_some()
            {
                return None;
            }
            unsafe {
                let fg = GetForegroundWindow();
                if fg == 0 {
                    return None;
                }
                let mut buf = [0u16; 64];
                let n = GetClassNameW(fg, buf.as_mut_ptr(), buf.len() as i32);
                if n <= 0 || String::from_utf16_lossy(&buf[..n as usize]) != WT_WINDOW_CLASS {
                    return None;
                }
                let console = GetConsoleWindow();
                if console == 0 || GetAncestor(console, GA_ROOTOWNER) != fg {
                    return None;
                }
                Some(fg)
            }
        }

        /// Full path of the executable that owns `hwnd`.
        fn window_exe(hwnd: isize) -> Option<std::path::PathBuf> {
            unsafe {
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, &mut pid);
                if pid == 0 {
                    return None;
                }
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if h == 0 {
                    return None;
                }
                let mut buf = [0u16; 1024];
                let mut len = buf.len() as u32;
                let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
                CloseHandle(h);
                if ok == 0 {
                    return None;
                }
                Some(String::from_utf16_lossy(&buf[..len as usize]).into())
            }
        }

        /// Whether the Windows Terminal that owns `hwnd` still has its
        /// Ctrl+Wheel zoom on (`experimental.scrollToZoom` not set to false).
        /// A settings file psmux cannot find or read means the terminal's
        /// default, which is on.  Read on every notch, so toggling it in the
        /// settings applies without a restart.
        fn scroll_to_zoom_on(hwnd: isize) -> bool {
            let Some(exe) = window_exe(hwnd) else { return true };
            let Some(local) = std::env::var_os("LOCALAPPDATA") else { return true };
            let path = super::wt_settings_path(&exe, std::path::Path::new(&local));
            std::fs::read_to_string(path)
                .map_or(true, |text| super::scroll_to_zoom_enabled(&text))
        }

        fn tap(vk: u8, up: bool) {
            unsafe {
                let scan = MapVirtualKeyW(vk as u32, 0) as u8;
                keybd_event(vk, scan, if up { KEYEVENTF_KEYUP } else { 0 }, 0);
            }
        }

        /// Ask the hosting Windows Terminal to zoom in or out by one step.
        /// Returns false, sending nothing, when the client is not running in the
        /// foreground Windows Terminal window or that terminal does not have
        /// Ctrl+Wheel zoom turned on, so the caller keeps treating the wheel as
        /// a scroll.
        pub fn request(zoom_in: bool) -> bool {
            let Some(fg) = hosting_terminal_foreground() else { return false };
            if !scroll_to_zoom_on(fg) {
                return false;
            }
            let vk = if zoom_in { VK_ADD } else { VK_SUBTRACT };
            // The wheel event carried Ctrl, but it may be released by now; press
            // it only in that case, or releasing it would cut the user's Ctrl hold
            // and turn the next notch into a plain scroll.
            let ctrl_held = unsafe { GetAsyncKeyState(VK_CONTROL as i32) } < 0;
            if !ctrl_held { tap(VK_CONTROL, false); }
            tap(vk, false);
            tap(vk, true);
            if !ctrl_held { tap(VK_CONTROL, true); }
            true
        }
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_ctrl_wheel_zoom.rs"]
mod tests_ctrl_wheel_zoom;

/// Last-resort modifier recovery for Enter on terminals that cannot encode one.
///
/// VT has no encoding for a modified Return, so a terminal that has nothing
/// better to say sends a bare `\r` and the modifier is simply gone by the time
/// psmux sees the key.  #121 papered over that by polling `GetAsyncKeyState`.
///
/// A poll reads the keyboard **now**, not at the time the key event was
/// generated, so it loses the race whenever event processing lags the
/// keystroke: the user has already let Shift go and Shift+Enter silently
/// becomes Enter, which in a node TUI means "submit" instead of "newline".
/// That is issue #611, and it gets worse the busier the host is.
///
/// The information is normally right there in the event.  Measured on Windows
/// 11 26200 with crossterm 0.29:
///
/// ```text
///   real Shift+Enter typed into Windows Terminal, seen by the ConPTY child:
///     REC DOWN vk=0x0D scan=0x1C uChar=0x000D ctrl=0x0010 [SHIFT]
///   which crossterm reports as:
///     KEY code=Enter mods=KeyModifiers(SHIFT) kind=Press
///
///   the bytes 1b 0d (VS Code / the Windows Terminal sendInput workaround),
///   written into a pseudoconsole in ONE write:
///     REC DOWN vk=0x0D scan=0x1C uChar=0x000D ctrl=0x0002 [LALT]
/// ```
///
/// So whenever the event carries **any** modifier it already answers the
/// question, and the poll can only corrupt it with stale hardware state (the
/// old code stripped a genuine ALT off the `1b 0d` form whenever the physical
/// Shift happened to still be down).  The poll is therefore consulted only for
/// a completely unmodified Enter, where nothing else is left to consult.
#[cfg(windows)]
pub fn augment_enter_shift(key: &mut crossterm::event::KeyEvent) {
    augment_enter_shift_with(key, || {
        #[link(name = "user32")]
        extern "system" {
            fn GetAsyncKeyState(vKey: i32) -> i16;
        }
        const VK_SHIFT: i32 = 0x10;
        unsafe { GetAsyncKeyState(VK_SHIFT) < 0 }
    })
}

/// [`augment_enter_shift`] with the hardware poll injected, so the "the event
/// wins over the poll" rule can be tested without a keyboard.
#[cfg(windows)]
pub fn augment_enter_shift_with<F: FnOnce() -> bool>(
    key: &mut crossterm::event::KeyEvent,
    shift_is_down: F,
) {
    use crossterm::event::{KeyCode, KeyModifiers};

    if !matches!(key.code, KeyCode::Enter) {
        return;
    }
    // The event already recorded what was held AT EVENT TIME.  Trust it.
    if !key.modifiers.is_empty() {
        return;
    }
    if shift_is_down() {
        key.modifiers.insert(KeyModifiers::SHIFT);
    }
}

// ---------------------------------------------------------------------------
// IME (Input Method Editor) management for prefix mode (issue #286)
// ---------------------------------------------------------------------------
//
// When an IME (e.g. Japanese, Chinese, Korean) is active, alphabetic
// keystrokes after the prefix key get intercepted by the IME composition
// engine instead of reaching psmux as raw key events.  We suppress the
// IME while in prefix mode and restore it afterwards.

/// Disable the IME on the console window.  Returns `true` if the IME was
/// previously open (so the caller knows whether to restore it later).
#[cfg(windows)]
pub fn ime_disable() -> bool {
    #[link(name = "imm32")]
    extern "system" {
        fn ImmGetContext(hWnd: isize) -> isize;
        fn ImmGetOpenStatus(hIMC: isize) -> i32;
        fn ImmSetOpenStatus(hIMC: isize, fOpen: i32) -> i32;
        fn ImmReleaseContext(hWnd: isize, hIMC: isize) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleWindow() -> isize;
    }
    unsafe {
        let hwnd = GetConsoleWindow();
        if hwnd == 0 { return false; }
        let himc = ImmGetContext(hwnd);
        if himc == 0 { return false; }
        let was_open = ImmGetOpenStatus(himc) != 0;
        if was_open {
            ImmSetOpenStatus(himc, 0);
        }
        ImmReleaseContext(hwnd, himc);
        was_open
    }
}

/// Restore (re-open) the IME on the console window.
#[cfg(windows)]
pub fn ime_restore() {
    #[link(name = "imm32")]
    extern "system" {
        fn ImmGetContext(hWnd: isize) -> isize;
        fn ImmSetOpenStatus(hIMC: isize, fOpen: i32) -> i32;
        fn ImmReleaseContext(hWnd: isize, hIMC: isize) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleWindow() -> isize;
    }
    unsafe {
        let hwnd = GetConsoleWindow();
        if hwnd == 0 { return; }
        let himc = ImmGetContext(hwnd);
        if himc == 0 { return; }
        ImmSetOpenStatus(himc, 1);
        ImmReleaseContext(hwnd, himc);
    }
}

#[cfg(test)]
#[cfg(all(test, windows))]
#[path = "../tests-rs/test_issue761_server_console_detach.rs"]
mod tests_issue761_server_console_detach;

#[cfg(test)]
#[cfg(windows)]
#[path = "../tests-rs/test_issue265_argv_backslash.rs"]
mod tests_issue265_argv_backslash;

#[cfg(test)]
#[cfg(windows)]
#[path = "../tests-rs/test_char_to_vk.rs"]
mod tests_char_to_vk;

#[cfg(test)]
#[cfg(windows)]
#[path = "../tests-rs/test_ctrlc_shell_classify.rs"]
mod tests_ctrlc_shell_classify;

// ─── Cygwin/MSYS pty (pipe) client support — issue #474 ─────────────────────
//
// When the psmux client runs under mintty (Git Bash, MSYS2) or any other
// Cygwin-style pty, stdin/stdout are named pipes, not a console. Console
// size APIs cannot see the real terminal there; the size instead comes from
// XTWINOPS (`CSI 18 t` query → `CSI 8 ; rows ; cols t` reply) parsed by the
// VT input reader, which stores it here for the TUI backend to consume.

/// Terminal size override for pipe-mode clients, packed as `cols << 16 | rows`.
/// Zero means "not in pipe mode / not yet known" and the backend falls through
/// to the console size APIs.
static PIPE_TERM_SIZE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Record the real terminal size reported over a raw VT pipe.
pub fn set_pipe_term_size(cols: u16, rows: u16) {
    if cols == 0 || rows == 0 {
        return;
    }
    PIPE_TERM_SIZE.store(((cols as u32) << 16) | rows as u32, std::sync::atomic::Ordering::SeqCst);
}

/// The pipe-mode terminal size, when one has been reported.
pub fn pipe_term_size() -> Option<(u16, u16)> {
    let v = PIPE_TERM_SIZE.load(std::sync::atomic::Ordering::SeqCst);
    if v == 0 {
        None
    } else {
        Some(((v >> 16) as u16, (v & 0xFFFF) as u16))
    }
}

/// Maps a ratatui colour onto the crossterm colour crossterm 0.29 writes.
/// Only the tests use it now, to prove `write_sgr_color` writes the bytes
/// crossterm would.
#[cfg(test)]
fn to_crossterm_color(c: ratatui::style::Color) -> crossterm::style::Color {
    use crossterm::style::Color as C;
    use ratatui::style::Color as R;
    match c {
        R::Reset => C::Reset,
        R::Black => C::Black,
        R::Red => C::DarkRed,
        R::Green => C::DarkGreen,
        R::Yellow => C::DarkYellow,
        R::Blue => C::DarkBlue,
        R::Magenta => C::DarkMagenta,
        R::Cyan => C::DarkCyan,
        R::Gray => C::Grey,
        R::DarkGray => C::DarkGrey,
        R::LightRed => C::Red,
        R::LightGreen => C::Green,
        R::LightYellow => C::Yellow,
        R::LightBlue => C::Blue,
        R::LightMagenta => C::Magenta,
        R::LightCyan => C::Cyan,
        R::White => C::White,
        R::Indexed(i) => C::AnsiValue(i),
        R::Rgb(r, g, b) => C::Rgb { r, g, b },
    }
}

/// A copy of ratatui-crossterm's private `ModifierDiff::queue`, needed because
/// [`PsmuxBackend::draw`] runs its own cell loop to add the extended
/// underline styles ratatui cannot express (issue #589).
fn queue_modifier_diff<W: std::io::Write>(
    w: &mut W,
    from: ratatui::style::Modifier,
    to: ratatui::style::Modifier,
) -> std::io::Result<()> {
    use crossterm::queue;
    use crossterm::style::{Attribute as A, SetAttribute};
    use ratatui::style::Modifier as M;

    let removed = from - to;
    if removed.contains(M::REVERSED) {
        queue!(w, SetAttribute(A::NoReverse))?;
    }
    let reset_intensity =
        removed.contains(M::BOLD) || removed.contains(M::DIM);
    if reset_intensity {
        queue!(w, SetAttribute(A::NormalIntensity))?;
        if to.contains(M::DIM) {
            queue!(w, SetAttribute(A::Dim))?;
        }
        if to.contains(M::BOLD) {
            queue!(w, SetAttribute(A::Bold))?;
        }
    }
    if removed.contains(M::ITALIC) {
        queue!(w, SetAttribute(A::NoItalic))?;
    }
    if removed.contains(M::UNDERLINED) {
        queue!(w, SetAttribute(A::NoUnderline))?;
    }
    if removed.contains(M::CROSSED_OUT) {
        queue!(w, SetAttribute(A::NotCrossedOut))?;
    }
    if removed.contains(M::HIDDEN) {
        queue!(w, SetAttribute(A::NoHidden))?;
    }
    if removed.contains(M::SLOW_BLINK) || removed.contains(M::RAPID_BLINK) {
        queue!(w, SetAttribute(A::NoBlink))?;
    }

    let added = to - from;
    if added.contains(M::REVERSED) {
        queue!(w, SetAttribute(A::Reverse))?;
    }
    if added.contains(M::BOLD) && !reset_intensity {
        queue!(w, SetAttribute(A::Bold))?;
    }
    if added.contains(M::ITALIC) {
        queue!(w, SetAttribute(A::Italic))?;
    }
    if added.contains(M::UNDERLINED) {
        queue!(w, SetAttribute(A::Underlined))?;
    }
    if added.contains(M::DIM) && !reset_intensity {
        queue!(w, SetAttribute(A::Dim))?;
    }
    if added.contains(M::CROSSED_OUT) {
        queue!(w, SetAttribute(A::CrossedOut))?;
    }
    if added.contains(M::HIDDEN) {
        queue!(w, SetAttribute(A::Hidden))?;
    }
    if added.contains(M::SLOW_BLINK) {
        queue!(w, SetAttribute(A::SlowBlink))?;
    }
    if added.contains(M::RAPID_BLINK) {
        queue!(w, SetAttribute(A::RapidBlink))?;
    }
    Ok(())
}

/// Same cell loop as `CrosstermBackend::draw`, with one addition: psmux
/// smuggles the extended underline style (SGR `4:0` .. `4:5`) through three
/// unused high bits of ratatui's `Modifier` (see `rendering::UL_STYLE_SHIFT`),
/// because ratatui has no modifier for double, curly, dotted or dashed
/// underscores.  Those bits are masked off here and turned into the matching
/// crossterm attribute, which emits `CSI 4:N m`, the same bytes tmux writes
/// through `Smulx` (tmux `tty.c` `tty_attributes`).  Issue #589.
///
/// Kept as a free function over any `Write` so it can be driven from a test
/// with a plain byte buffer; `PsmuxWriter` is a real console handle.
pub fn draw_cells<'a, W, I>(w: &mut W, content: I) -> std::io::Result<()>
where
    W: std::io::Write,
    I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
{
    use crossterm::cursor::MoveTo;
    use crossterm::queue;
    use crossterm::style::{Attribute as CtAttribute, Print, SetAttribute};
    use ratatui::style::Modifier;

    let mut fg = ratatui::style::Color::Reset;
    let mut bg = ratatui::style::Color::Reset;
    let mut underline_color = ratatui::style::Color::Reset;
    let mut modifier = Modifier::empty();
    let mut ul_style: u8 = 0;
    let mut overline = false;
    let mut last_pos: Option<(u16, u16)> = None;
    for (x, y, cell) in content {
        if !matches!(last_pos, Some((px, py)) if x == px + 1 && y == py) {
            queue!(*w, MoveTo(x, y))?;
        }
        last_pos = Some((x, y));

        let cell_modifier = crate::rendering::strip_ul_style(cell.modifier);
        if cell_modifier != modifier {
            queue_modifier_diff(&mut *w, modifier, cell_modifier)?;
            modifier = cell_modifier;
        }

        // The extended style is emitted after the modifier diff on
        // purpose: the diff may have written a plain `4`, and `4:3` must
        // come last to win.  A style of 0 means "no underline" and is
        // already covered by the diff's `24`.
        let cell_ul = if cell_modifier.contains(Modifier::UNDERLINED) {
            crate::rendering::ul_style_of(cell.modifier).max(1)
        } else {
            0
        };
        if cell_ul != ul_style {
            match cell_ul {
                1 => queue!(*w, SetAttribute(CtAttribute::Underlined))?,
                2 => queue!(*w, SetAttribute(CtAttribute::DoubleUnderlined))?,
                3 => queue!(*w, SetAttribute(CtAttribute::Undercurled))?,
                4 => queue!(*w, SetAttribute(CtAttribute::Underdotted))?,
                5 => queue!(*w, SetAttribute(CtAttribute::Underdashed))?,
                _ => {}
            }
            ul_style = cell_ul;
        }

        // SGR 53 overline, from its smuggled bit (crate::rendering). The
        // modifier diff never writes `0`, so it cannot have cleared it.
        let cell_overline = crate::rendering::overline_of(cell.modifier);
        if cell_overline != overline {
            w.write_all(if cell_overline { b"\x1b[53m" } else { b"\x1b[55m" })?;
            overline = cell_overline;
        }

        if cell.fg != fg {
            write_sgr_color(w, 38, cell.fg)?;
            fg = cell.fg;
        }
        if cell.bg != bg {
            write_sgr_color(w, 48, cell.bg)?;
            bg = cell.bg;
        }
        if cell.underline_color != underline_color {
            write_underline_color(w, cell.underline_color)?;
            underline_color = cell.underline_color;
        }

        queue!(*w, Print(cell.symbol()))?;
    }

    write_sgr_color(w, 38, ratatui::style::Color::Reset)?;
    write_sgr_color(w, 48, ratatui::style::Color::Reset)?;
    write_underline_color(w, ratatui::style::Color::Reset)?;
    queue!(*w, SetAttribute(CtAttribute::Reset))
}

/// Writes an SGR 38 (foreground) or 48 (background) colour, byte for byte
/// what crossterm's `SetForegroundColor` / `SetBackgroundColor` write.
///
/// Not through crossterm on purpose: crossterm's `Colored` writes NOTHING
/// when `NO_COLOR` is set in the environment (crossterm 0.29
/// `style/types/colored.rs`, `ansi_color_disabled_memoized`), so a user who
/// exported `NO_COLOR` got a client that drew every pane, border and status
/// line without colour.  `NO_COLOR` asks a program not to colour its own
/// output; a multiplexer relaying its panes' colours is not that, and tmux
/// has no `NO_COLOR` handling at all.  The panes still inherit `NO_COLOR`
/// and honour it themselves.
fn write_sgr_color<W: std::io::Write>(
    w: &mut W,
    base: u8,
    color: ratatui::style::Color,
) -> std::io::Result<()> {
    use ratatui::style::Color as R;
    match color {
        R::Reset => write!(w, "\x1b[{}m", base + 1),
        R::Rgb(r, g, b) => write!(w, "\x1b[{base};2;{r};{g};{b}m"),
        other => match ansi_index(other) {
            Some(idx) => write!(w, "\x1b[{base};5;{idx}m"),
            None => Ok(()),
        },
    }
}

/// The 256 colour palette index of a named or indexed ratatui colour, the
/// same numbers crossterm writes for them.
fn ansi_index(color: ratatui::style::Color) -> Option<u8> {
    use ratatui::style::Color as R;
    Some(match color {
        R::Black => 0,
        R::Red => 1,
        R::Green => 2,
        R::Yellow => 3,
        R::Blue => 4,
        R::Magenta => 5,
        R::Cyan => 6,
        R::Gray => 7,
        R::DarkGray => 8,
        R::LightRed => 9,
        R::LightGreen => 10,
        R::LightYellow => 11,
        R::LightBlue => 12,
        R::LightMagenta => 13,
        R::LightCyan => 14,
        R::White => 15,
        R::Indexed(i) => i,
        R::Reset | R::Rgb(..) => return None,
    })
}

/// Writes the SGR 58 underline colour in the COLON subparameter form, and SGR
/// 59 to clear it.
///
/// crossterm's `SetUnderlineColor` emits the semicolon form (`58;5;9`), which
/// the Windows system conhost does not understand: it skips the 58, then reads
/// the remaining arguments as ordinary SGR parameters, so `58;5;9` arrives at
/// the outer terminal as blink plus strikethrough and `58;2;255;0;0` ends in a
/// `0` that resets every attribute.  The colon form is passed through
/// untouched by conhost, is what tmux's own `Setulc`/`Setulc1` capabilities
/// use (tmux `tty-features.c:157`), and is what Windows Terminal, `WezTerm`
/// and `kitty` accept.  Issue #589.
fn write_underline_color<W: std::io::Write>(
    w: &mut W,
    color: ratatui::style::Color,
) -> std::io::Result<()> {
    use ratatui::style::Color as R;
    match color {
        R::Reset => w.write_all(b"\x1b[59m"),
        R::Rgb(r, g, b) => {
            write!(w, "\x1b[58:2::{r}:{g}:{b}m")
        }
        other => match ansi_index(other) {
            Some(idx) => write!(w, "\x1b[58:5:{idx}m"),
            None => Ok(()),
        },
    }
}

/// TUI backend for the psmux client: [`ratatui::backend::CrosstermBackend`]
/// over [`PsmuxWriter`], with one twist — `size()`/`window_size()` consult the
/// pipe-mode override first so a client attached over a Cygwin pty or a
/// no-ConPTY SSH channel renders at the real terminal size even though the
/// console size APIs cannot see that terminal. Outside pipe mode the override
/// is never set and every call delegates.
///
/// It also owns the host cursor for the length of a frame (#697), see
/// [`HostCursor`].
pub struct PsmuxBackend<W: std::io::Write = PsmuxWriter> {
    inner: ratatui::backend::CrosstermBackend<W>,
    cursor: HostCursor,
    /// The console size read once at [`Self::begin_frame`] and answered for
    /// every size question until [`Self::end_frame`]: ratatui's autoresize
    /// inside `draw` and the cursor settle after it ask again within the
    /// same frame, and each read is a console round trip.
    frame_size: Option<ratatui::layout::Size>,
    /// Where a size is read from before crossterm is asked: the console the
    /// frames go to ([`console_window_size`]); a test hands in its own.
    size_source: fn() -> Option<(u16, u16)>,
}

/// The visible window of the console this process writes to, as crossterm's
/// `terminal::size()` reports it (right minus left plus one, bottom minus top
/// plus one), read through the standard output handle the frames are written
/// to.  crossterm opens `CONOUT$`, reads it and closes it on every call: three
/// console round trips where this is one (about 0.2 ms against 0.05 ms in a
/// Hyper-V guest, and the client asked three times per keystroke).  `None`
/// when standard output is not a console, so the caller falls back to
/// crossterm.
#[cfg(windows)]
fn console_window_size() -> Option<(u16, u16)> {
    use windows_sys::Win32::System::Console::{
        GetConsoleScreenBufferInfo, GetStdHandle, CONSOLE_SCREEN_BUFFER_INFO, STD_OUTPUT_HANDLE,
    };
    unsafe {
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        if h.is_null() || h as isize == -1 {
            return None;
        }
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
        if GetConsoleScreenBufferInfo(h, &mut info) == 0 {
            return None;
        }
        let w = info.srWindow;
        let cols = (i32::from(w.Right) - i32::from(w.Left) + 1).clamp(1, i32::from(u16::MAX)) as u16;
        let rows = (i32::from(w.Bottom) - i32::from(w.Top) + 1).clamp(1, i32::from(u16::MAX)) as u16;
        Some((cols, rows))
    }
}

#[cfg(not(windows))]
fn console_window_size() -> Option<(u16, u16)> {
    None
}

impl<W: std::io::Write> PsmuxBackend<W> {
    pub fn new(writer: W) -> Self {
        Self {
            inner: ratatui::backend::CrosstermBackend::new(writer),
            cursor: HostCursor::default(),
            frame_size: None,
            size_source: console_window_size,
        }
    }

    /// A backend whose size comes from `source` (tests).
    #[cfg(test)]
    pub fn with_size_source(writer: W, source: fn() -> Option<(u16, u16)>) -> Self {
        let mut b = Self::new(writer);
        b.size_source = source;
        b
    }

    /// The size read from the console now, never the frame's copy.
    fn read_size(&self) -> std::io::Result<ratatui::layout::Size> {
        if let Some((cols, rows)) = pipe_term_size() {
            return Ok(ratatui::layout::Size::new(cols, rows));
        }
        if let Some((cols, rows)) = (self.size_source)() {
            return Ok(ratatui::layout::Size::new(cols, rows));
        }
        ratatui::backend::Backend::size(&self.inner)
    }

    /// Start a frame: from here until [`Self::end_frame`] cursor requests are
    /// recorded instead of written, and ratatui's own end of draw flush is
    /// held back, so the frame reaches the host as ONE write.
    pub fn begin_frame(&mut self) {
        self.cursor.begin_frame();
        self.frame_size = self.read_size().ok();
    }

    /// Ask for the cursor to be shown at `pos` (0-based) when the frame ends.
    /// `None` leaves whatever ratatui asked for during the draw.
    pub fn request_cursor(&mut self, pos: Option<(u16, u16)>) {
        if let Some(p) = pos {
            self.cursor.request(Some(p));
        }
    }

    /// Ask for the hidden cursor to rest at `pos` (0-based) when the frame ends.
    pub fn park_cursor(&mut self, pos: (u16, u16)) {
        self.cursor.request_park(pos);
    }

    /// Bytes that must follow the frame content inside the same write but do
    /// not move the cursor on their own (DECSCUSR).
    pub fn queue_raw(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        std::io::Write::write_all(&mut self.inner, bytes)
    }

    /// Bytes that DO move the cursor (the OSC 8 overlay): hidden first like a
    /// cell draw.
    pub fn queue_drawing(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let mut pre = Vec::new();
        self.cursor.before_draw(&mut pre);
        self.queue_raw(&pre)?;
        self.queue_raw(bytes)
    }

    /// Finish the frame: settle the cursor with the fewest bytes and flush
    /// everything in one write.
    pub fn end_frame(&mut self) -> std::io::Result<()> {
        let mut out = Vec::new();
        self.cursor.end_frame(&mut out);
        self.frame_size = None;
        self.queue_raw(&out)?;
        std::io::Write::flush(&mut self.inner)
    }
}

/// What the host terminal's cursor is doing, and what the current frame wants
/// it to do (#697).
///
/// ratatui writes the cell diff first and hides the cursor after it
/// (`apply_buffer_with_cursor`), and psmux then showed the cursor again with a
/// separate write.  Every frame therefore drew its cells with the host cursor
/// still VISIBLE, so the host showed the cursor running to each changed cell
/// (a spinner in fzf's prompt line is 80 columns away) and back: the flicker
/// in fzf-lua's live_grep.  tmux hides the cursor BEFORE it draws
/// (`screen-redraw.c` `screen_redraw_screen`: `tty_update_mode(tty, tty->mode
/// & ~CURSOR_MODES, NULL)` ahead of the lines, restored by
/// `server_client_reset_state`), and `tty_update_mode` only writes cnorm or
/// civis when the mode actually changes.  This does the same:
///
/// * a frame that draws cells hides a visible cursor before the first cell,
/// * a frame that draws nothing writes nothing unless the cursor moved or
///   changed visibility,
/// * the cursor is shown again only after it has been put where it belongs.
#[derive(Debug, Clone)]
pub struct HostCursor {
    /// The host terminal shows the cursor (the last visibility write was ?25h).
    shown: bool,
    /// Where the host cursor sits, when psmux knows it.  `None` after cells
    /// were drawn (the cursor ends wherever the last cell left it).
    at: Option<(u16, u16)>,
    /// Inside begin_frame .. end_frame.
    in_frame: bool,
    /// What the frame wants when it ends: `None` hidden, `Some` shown there.
    want: Option<(u16, u16)>,
    /// ratatui asked for show_cursor without a position yet.
    want_show_here: bool,
    /// Where a hidden cursor should rest when the frame ends (tmux moves the
    /// cursor even with DECTCEM off, and IME composition anchors to it).
    park: Option<(u16, u16)>,
}

impl Default for HostCursor {
    fn default() -> Self {
        // Unknown host state: assume visible and unplaced so the first frame
        // hides before drawing and positions explicitly.
        Self { shown: true, at: None, in_frame: false, want: None, want_show_here: false, park: None }
    }
}

impl HostCursor {
    pub fn begin_frame(&mut self) {
        self.in_frame = true;
        self.want = None;
        self.want_show_here = false;
        self.park = None;
    }

    /// Where the cursor rests while hidden at the end of this frame.
    pub fn request_park(&mut self, pos: (u16, u16)) {
        self.park = Some(pos);
    }

    pub fn in_frame(&self) -> bool {
        self.in_frame
    }

    /// Called before any byte that moves the cursor is written.
    pub fn before_draw(&mut self, out: &mut Vec<u8>) {
        if self.shown {
            out.extend_from_slice(b"\x1b[?25l");
            self.shown = false;
        }
        self.at = None;
    }

    /// The cursor was moved behind psmux's back (clear, append_lines).
    pub fn forget_position(&mut self) {
        self.at = None;
    }

    pub fn request(&mut self, want: Option<(u16, u16)>) {
        self.want = want;
        self.want_show_here = false;
    }

    /// ratatui's show_cursor inside a frame: shown, position to follow.
    pub fn request_show(&mut self) {
        self.want_show_here = true;
    }

    /// ratatui's set_cursor_position inside a frame.
    pub fn request_position(&mut self, pos: (u16, u16)) {
        if self.want_show_here || self.want.is_some() {
            self.want = Some(pos);
            self.want_show_here = false;
        } else {
            // A position without show: move while hidden.
            self.want = None;
            self.at = None;
        }
    }

    /// Settle the host cursor to what the frame asked for.
    pub fn end_frame(&mut self, out: &mut Vec<u8>) {
        self.in_frame = false;
        match self.want {
            Some((x, y)) => {
                if self.at != Some((x, y)) {
                    // Moving a visible cursor across the screen is itself a
                    // visible jump only when it goes somewhere new; hiding
                    // for that would blink it instead, so only CUP here.
                    use std::io::Write as _;
                    let _ = write!(out, "\x1b[{};{}H", y + 1, x + 1);
                    self.at = Some((x, y));
                }
                if !self.shown {
                    out.extend_from_slice(b"\x1b[?25h");
                    self.shown = true;
                }
            }
            None => {
                if self.want_show_here {
                    if !self.shown {
                        out.extend_from_slice(b"\x1b[?25h");
                        self.shown = true;
                    }
                } else {
                    if self.shown {
                        out.extend_from_slice(b"\x1b[?25l");
                        self.shown = false;
                    }
                    if let Some((x, y)) = self.park {
                        if self.at != Some((x, y)) {
                            use std::io::Write as _;
                            let _ = write!(out, "\x1b[{};{}H", y + 1, x + 1);
                            self.at = Some((x, y));
                        }
                    }
                }
            }
        }
        self.want_show_here = false;
    }

    /// Outside a frame: an immediate visibility write (shutdown, startup).
    pub fn set_shown(&mut self, shown: bool) {
        self.shown = shown;
    }

    pub fn set_at(&mut self, pos: Option<(u16, u16)>) {
        self.at = pos;
    }
}

// The client's shutdown path drives the backend directly as an `io::Write`
// (crossterm `execute!` for SGR/cursor resets) — delegate to the inner
// CrosstermBackend, which forwards to the writer.
impl<W: std::io::Write> std::io::Write for PsmuxBackend<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        std::io::Write::write(&mut self.inner, buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.inner)
    }
}

impl<W: std::io::Write> ratatui::backend::Backend for PsmuxBackend<W> {
    type Error = std::io::Error;

    /// Same cell loop as `CrosstermBackend::draw`, with one addition: psmux
    /// smuggles the extended underline style (SGR `4:0` .. `4:5`) through
    /// three unused high bits of ratatui's `Modifier` (see
    /// `rendering::UL_STYLE_SHIFT`), because ratatui has no modifier for
    /// double, curly, dotted or dashed underscores.  Those bits are masked off
    /// here and turned into the matching crossterm attribute, which emits
    /// `CSI 4:N m`, the same bytes tmux writes through `Smulx` (tmux `tty.c`
    /// `tty_attributes`).  Issue #589.
    fn draw<'a, I>(&mut self, content: I) -> std::io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
    {
        // Hide a visible cursor before the first cell, never after (#697).
        // A frame with no changed cell writes nothing at all.
        let mut content = content.peekable();
        if content.peek().is_none() {
            return Ok(());
        }
        let mut pre = Vec::new();
        self.cursor.before_draw(&mut pre);
        self.queue_raw(&pre)?;
        draw_cells(&mut self.inner, content)
    }

    fn hide_cursor(&mut self) -> std::io::Result<()> {
        if self.cursor.in_frame() {
            self.cursor.request(None);
            return Ok(());
        }
        self.cursor.set_shown(false);
        ratatui::backend::Backend::hide_cursor(&mut self.inner)
    }

    fn show_cursor(&mut self) -> std::io::Result<()> {
        if self.cursor.in_frame() {
            self.cursor.request_show();
            return Ok(());
        }
        self.cursor.set_shown(true);
        ratatui::backend::Backend::show_cursor(&mut self.inner)
    }

    fn get_cursor_position(&mut self) -> std::io::Result<ratatui::layout::Position> {
        ratatui::backend::Backend::get_cursor_position(&mut self.inner)
    }

    fn set_cursor_position<P: Into<ratatui::layout::Position>>(&mut self, position: P) -> std::io::Result<()> {
        let p: ratatui::layout::Position = position.into();
        if self.cursor.in_frame() {
            self.cursor.request_position((p.x, p.y));
            return Ok(());
        }
        self.cursor.set_at(Some((p.x, p.y)));
        ratatui::backend::Backend::set_cursor_position(&mut self.inner, p)
    }

    fn clear(&mut self) -> std::io::Result<()> {
        self.cursor.forget_position();
        ratatui::backend::Backend::clear(&mut self.inner)
    }

    fn clear_region(&mut self, clear_type: ratatui::backend::ClearType) -> std::io::Result<()> {
        self.cursor.forget_position();
        ratatui::backend::Backend::clear_region(&mut self.inner, clear_type)
    }

    fn append_lines(&mut self, n: u16) -> std::io::Result<()> {
        self.cursor.forget_position();
        ratatui::backend::Backend::append_lines(&mut self.inner, n)
    }

    fn size(&self) -> std::io::Result<ratatui::layout::Size> {
        if let Some(size) = self.frame_size {
            return Ok(size);
        }
        self.read_size()
    }

    fn window_size(&mut self) -> std::io::Result<ratatui::backend::WindowSize> {
        if let Some((cols, rows)) = pipe_term_size() {
            return Ok(ratatui::backend::WindowSize {
                columns_rows: ratatui::layout::Size::new(cols, rows),
                pixels: ratatui::layout::Size::new(0, 0),
            });
        }
        ratatui::backend::Backend::window_size(&mut self.inner)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        // ratatui flushes at the end of every draw; inside a frame the flush
        // belongs to end_frame so content and cursor leave as ONE write.
        if self.cursor.in_frame() {
            return Ok(());
        }
        ratatui::backend::Backend::flush(&mut self.inner)
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_typing_frame_size_reads.rs"]
mod tests_typing_frame_size_reads;

#[cfg(test)]
#[path = "../tests-rs/test_issue697_cursor_flicker.rs"]
mod tests_issue697_cursor_flicker;

#[cfg(test)]
#[path = "../tests-rs/test_issue726_hidden_cursor_ime_park.rs"]
mod tests_issue726_hidden_cursor_ime_park;

#[cfg(test)]
#[path = "../tests-rs/test_issue589_undercurl.rs"]
mod tests_issue589_undercurl;

#[cfg(test)]
#[path = "../tests-rs/test_sgr_bold_dim_overline.rs"]
mod tests_sgr_bold_dim_overline;

#[cfg(test)]
#[path = "../tests-rs/test_no_color_client.rs"]
mod tests_no_color_client;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_issue599_data_root_mutex.rs"]
mod tests_issue599_data_root_mutex;

#[cfg(test)]
#[path = "../tests-rs/test_issue608_priority.rs"]
mod tests_issue608_priority;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_issue646_osc_drain.rs"]
mod tests_issue646_osc_drain;
