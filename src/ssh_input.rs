//! SSH VT Input — transparent mouse + keyboard support over SSH on Windows.
//!
//! ## Problem
//!
//! ConPTY does **not** translate VT mouse escape sequences (SGR `\x1b[<…M`,
//! X10 `\x1b[M…`) into native `MOUSE_EVENT` `INPUT_RECORD`s.  When psmux
//! runs over SSH, the remote terminal sends SGR mouse bytes through:
//!
//! ```text
//!   remote terminal → SSH client → sshd → ConPTY input pipe
//!     → ConPTY does NOT convert to MOUSE_EVENT
//!       → crossterm's ReadConsoleInputW never sees mouse events
//! ```
//!
//! ## Solution
//!
//! When an SSH session is detected, this module:
//!
//! 1. Configures the console stdin for raw input (no echo, no line edit,
//!    no Quick Edit) with `ENABLE_MOUSE_INPUT` and
//!    `ENABLE_VIRTUAL_TERMINAL_INPUT` (VTI).  VTI is **critical** — without
//!    it, ConPTY's input parser intercepts CSI sequences from the SSH data
//!    stream (including SGR mouse `\x1b[<…M`) and discards those it doesn't
//!    recognise.  With VTI, ConPTY passes raw bytes through as `KEY_EVENT`
//!    records with `u_char` set, which our VT parser reassembles.
//! 2. Spawns a dedicated reader thread that calls `ReadConsoleInputW` in a
//!    tight loop.
//! 3. Handles **two kinds** of `KEY_EVENT` records:
//!    - `u_char != 0` — character data (ConPTY passed unrecognised VT bytes
//!      through as individual characters).  Fed into a fast VT state-machine
//!      parser that decodes SGR/X10 mouse, CSI keyboard, SS3 function keys,
//!      bracketed paste, Alt+key, and plain characters.
//!    - `u_char == 0` — virtual-key events (ConPTY recognised the VT
//!      sequence and translated it, e.g. VK_UP for `\x1b[A`).  Mapped
//!      directly to `crossterm::event::Event` via VK-code lookup.
//! 4. Delivers events through a bounded `mpsc::sync_channel` — the client
//!    event loop reads via [`InputSource::read_timeout`] /
//!    [`InputSource::try_read`].
//!
//! Resize events (`WINDOW_BUFFER_SIZE_EVENT`) and native `MOUSE_EVENT`
//! records are forwarded directly.
//!
//! On non-Windows platforms (or when not under SSH), [`InputSource`] simply
//! delegates to `crossterm::event`.
//!
//! ## Debugging
//!
//! Set `PSMUX_SSH_DEBUG=1` to write a detailed trace of every INPUT_RECORD
//! and emitted event to `~/.psmux/ssh_input.log`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    MouseButton, MouseEvent, MouseEventKind,
};

/// Explicitly (re-)send the VT mouse-enable escape sequences to stdout.
///
/// Over SSH, ConPTY may consume DECSET 1000/1002/1003/1006 from the output
/// stream and NOT forward them to sshd.  This tries several approaches:
///  1. `WriteFile` on the raw console output handle (may bypass ConPTY VT
///     processing in some Windows builds).
///  2. A regular `write_all` to stdout (belt-and-suspenders).
///
/// Call this **after** crossterm's `EnableMouseCapture` and `InputSource::new`.
///
/// The DEC private mode escape sequences for mouse reporting:
///   1000 = basic mouse tracking
///   1002 = button-event tracking (drag)
///   1003 = any-event tracking (motion)
///   1006 = SGR extended mouse format
#[cfg(windows)]
const MOUSE_ENABLE: &[u8] = b"\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h";

/// Whether a pane in the client's current window asked for all motion
/// tracking (DECSET 1003), as the server reports it with every frame.
static OUTER_MOUSE_ALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The mouse modes the VT input path (SSH) asks the outer terminal for
/// (issue #1139).
///
/// tmux asks for button event tracking (1000 + 1002) and adds all motion
/// (1003) only while a pane in the window wants it (server-client.c,
/// `server_client_reset_state`; tty.c `tty_update_mode`).  psmux used to ask
/// for 1003 unconditionally over SSH, so a pointer resting over the window
/// sent a steady stream of SGR reports through sshd, and any network pause
/// that split one of them typed its tail into the pane.
///
/// Without 1003 the `?1003l` comes FIRST: the sshd session's conhost has
/// already mirrored `ENABLE_MOUSE_INPUT` outward as `?1003;1006h`, so the
/// terminal has to be told to stop.  Putting it first matters for terminals
/// with a single tracking mode (xterm, kitty, VTE): there `?1003l` while 1003
/// is the current mode turns tracking off, and the `?1000h ?1002h` after it
/// turn button tracking back on.  Terminals with one flag per mode (WezTerm,
/// Alacritty) just clear the motion flag.
pub(crate) fn vt_mouse_enable_bytes(all_motion: bool) -> &'static [u8] {
    if all_motion {
        b"\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h"
    } else {
        b"\x1b[?1003l\x1b[?1000h\x1b[?1002h\x1b[?1006h"
    }
}

/// Record whether the current window wants all motion tracking (client side,
/// every frame).  On a change, the VT input path re-sends its mouse modes so
/// the outer terminal follows the pane, as tmux re-evaluates the mode on
/// every redraw.  The local console and pipe paths are untouched.
pub fn set_outer_mouse_all(on: bool) {
    let was = OUTER_MOUSE_ALL.swap(on, std::sync::atomic::Ordering::Relaxed);
    if was != on && needs_vt_input() && !pipe_mode_active() {
        ssh_debug_log(&format!("outer mouse mode: all motion {} (issue #1139)", if on { "on" } else { "off" }));
        send_mouse_enable();
    }
}

#[cfg(windows)]
pub fn send_mouse_enable() {
    // Issue #457: on builds whose ConPTY cannot round-trip VT mouse over SSH,
    // enabling mouse reporting is actively dangerous.  The bypass WriteFile
    // below reaches the client terminal even when ConPTY would otherwise have
    // swallowed the DECSET, so the terminal starts reporting mouse; the first
    // click/drag sends an SGR mouse report (`\x1b[<…M`) back through sshd into
    // ConPTY input, where the old conhost VT parser fast-fails (0xc0000409)
    // and takes the pane process down with it.  A non-working mouse is fine;
    // a dead session is not — so do not enable mouse on these builds at all.
    if !conpty_mouse_supported() {
        ssh_debug_log(&format!(
            "send_mouse_enable: SUPPRESSED — Windows build {} < {} cannot accept \
             mouse over SSH (issue #457); leaving mouse reporting disabled. \
             Set {}=1 to override if this host's conhost handles mouse (issue #573)",
            windows_build_number().map_or_else(|| "unknown".to_string(), |b| b.to_string()),
            CONPTY_MOUSE_MIN_BUILD,
            FORCE_MOUSE_ENV,
        ));
        return;
    }

    ssh_debug_log("send_mouse_enable: writing mouse-enable VT sequences to stdout");
    let modes = vt_mouse_enable_bytes(OUTER_MOUSE_ALL.load(std::sync::atomic::Ordering::Relaxed));

    // Approach 1: WriteFile on the raw output handle.
    // This uses the Win32 file I/O path rather than WriteConsole, which
    // may behave differently under ConPTY.
    unsafe {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetStdHandle(nStdHandle: u32) -> *mut std::ffi::c_void;
            fn WriteFile(
                hFile: *mut std::ffi::c_void,
                lpBuffer: *const u8,
                nNumberOfBytesToWrite: u32,
                lpNumberOfBytesWritten: *mut u32,
                lpOverlapped: *mut std::ffi::c_void,
            ) -> i32;
        }
        const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        if !h.is_null() && h != (-1isize) as *mut std::ffi::c_void {
            let mut written: u32 = 0;
            let ok = WriteFile(
                h,
                modes.as_ptr(),
                modes.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            );
            ssh_debug_log(&format!(
                "send_mouse_enable: WriteFile ok={} written={}",
                ok, written,
            ));
        } else {
            ssh_debug_log("send_mouse_enable: GetStdHandle(STDOUT) failed");
        }
    }

    // Approach 2: standard Rust stdout write (goes through ConPTY normally).
    use std::io::Write;
    let mut out = io::stdout().lock();
    let _ = out.write_all(modes);
    let _ = out.flush();
    ssh_debug_log("send_mouse_enable: stdout write_all done");

    // Approach 3: Also send a Device Status Report (DSR) probe.
    // If ConPTY is in VT pass-through mode, the query \x1b[5n should reach
    // the client terminal, which responds with \x1b[0n.  If we later see
    // that response in our reader thread (as KEY_EVENT chars: ESC [ 0 n),
    // it proves output→client→input roundtrip works through ConPTY.
    // If we don't see it, ConPTY is consuming VT queries (Windows 10).
    const DSR_PROBE: &[u8] = b"\x1b[5n";
    let _ = out.write_all(DSR_PROBE);
    let _ = out.flush();
    ssh_debug_log("send_mouse_enable: DSR probe \\x1b[5n sent (expect \\x1b[0n response)");

    // Also log the stdout console mode for diagnostics.
    unsafe {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetStdHandle(nStdHandle: u32) -> *mut std::ffi::c_void;
            fn GetConsoleMode(h: *mut std::ffi::c_void, mode: *mut u32) -> i32;
            fn SetConsoleMode(h: *mut std::ffi::c_void, mode: u32) -> i32;
        }
        const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
        const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        if !h.is_null() && h != (-1isize) as *mut std::ffi::c_void {
            let mut mode: u32 = 0;
            if GetConsoleMode(h, &mut mode) != 0 {
                let vtp = mode & 0x0004 != 0; // ENABLE_VIRTUAL_TERMINAL_PROCESSING
                ssh_debug_log(&format!(
                    "stdout console mode: 0x{:04X} VTP={} (pass-through={})",
                    mode, vtp, if vtp { "likely" } else { "NO" },
                ));
            }
        }
        // Verify and restore VTI + MOUSE_INPUT on stdin — these can be
        // cleared by crossterm's raw_mode toggle or ConPTY internal resets.
        let hin = GetStdHandle(STD_INPUT_HANDLE);
        if !hin.is_null() && hin != (-1isize) as *mut std::ffi::c_void {
            let mut mode: u32 = 0;
            if GetConsoleMode(hin, &mut mode) != 0 {
                let vti = mode & 0x0200 != 0;
                let mouse = mode & 0x0010 != 0;
                ssh_debug_log(&format!(
                    "stdin console mode: 0x{:04X} VTI={} MOUSE={}",
                    mode, vti, mouse,
                ));
                if !vti || !mouse {
                    let fixed = mode | 0x0200 | 0x0010; // VTI + ENABLE_MOUSE_INPUT
                    SetConsoleMode(hin, fixed);
                    ssh_debug_log(&format!(
                        "stdin mode restored: 0x{:04X} -> 0x{:04X}",
                        mode, fixed,
                    ));
                }
            }
        }
    }
}

#[cfg(not(windows))]
pub fn send_mouse_enable() {
    // On Unix, crossterm's EnableMouseCapture already works correctly.
}

/// Keep-alive re-arm of mouse reporting, safe to call periodically in ANY
/// input mode — unlike [`send_mouse_enable`], which is only safe in VT input
/// mode (see the local-console branch below for why).
///
/// Windows Terminal can silently drop a ConPTY client's mouse registration
/// (observed after window resizes and across long-lived local sessions):
/// keys keep flowing but WT stops reporting mouse entirely until the DECSET
/// 1000/1002/1003/1006 registration is re-written to the output stream.
/// Historically psmux re-sent it only in SSH mode, so a local WT session
/// stayed mouse-dead until the client restarted (detach/reattach).
///
/// Mode routing:
///  * pipe mode (mintty / Cygwin pty / no-PTY SSH) — re-send the curated pipe
///    mode set (which deliberately excludes 1003 motion reporting).
///  * VT input mode (SSH / JediTerm / WezTerm) — full [`send_mouse_enable`],
///    including the stdin VTI restore and the DSR probe.
///  * local Windows console — write ONLY the DECSET bytes and re-assert
///    `ENABLE_MOUSE_INPUT`.  The full function must not run here: its stdin
///    restore forces `ENABLE_VIRTUAL_TERMINAL_INPUT` on, which makes conhost
///    deliver keystrokes as VT byte sequences that the crossterm
///    INPUT_RECORD reader would surface as garbled text; and the DSR probe's
///    `\x1b[0n` reply would leak into the active pane as ESC [ 0 n
///    keystrokes.
#[cfg(windows)]
pub fn send_mouse_keepalive() {
    if pipe_mode_active() {
        pipe_send_modes_enable();
        return;
    }
    if needs_vt_input() {
        send_mouse_enable();
        return;
    }
    // `PSMUX_FORCE_MOUSE=0` is an explicit "no mouse on this host" opt-out and
    // still silences the whole keep-alive.
    if !keepalive_reasserts_mouse_input() {
        return;
    }
    // Issue #457's build gate covers the DECSET BYTE WRITES only.  On old
    // conhost builds the bypass write below could reach the terminal, and the
    // SGR report the terminal then sent back through the ConPTY input pipe
    // fast-failed that build's VT input parser.  Re-asserting the Win32
    // `ENABLE_MOUSE_INPUT` flag carries none of that risk and must NOT be
    // gated: it is the only part of this function that actually restores the
    // registration (issue #597, see `keepalive_reasserts_mouse_input`).
    let write_decset_registration = conpty_mouse_supported();
    // Belt-and-suspenders pair mirroring send_mouse_enable: raw WriteFile on
    // the console output handle plus a buffered stdout write.  Both are
    // idempotent for the terminal, so re-sending every refresh is harmless.
    unsafe {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetStdHandle(nStdHandle: u32) -> *mut std::ffi::c_void;
            fn WriteFile(
                hFile: *mut std::ffi::c_void,
                lpBuffer: *const u8,
                nNumberOfBytesToWrite: u32,
                lpNumberOfBytesWritten: *mut u32,
                lpOverlapped: *mut std::ffi::c_void,
            ) -> i32;
            fn GetConsoleMode(h: *mut std::ffi::c_void, mode: *mut u32) -> i32;
            fn SetConsoleMode(h: *mut std::ffi::c_void, mode: u32) -> i32;
        }
        const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
        const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        if write_decset_registration && !h.is_null() && h != (-1isize) as *mut std::ffi::c_void {
            let mut written: u32 = 0;
            let _ = WriteFile(
                h,
                MOUSE_ENABLE.as_ptr(),
                MOUSE_ENABLE.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            );
        }
        // Re-assert ENABLE_MOUSE_INPUT if a console reset cleared it.  VTI
        // (0x0200) is intentionally left alone — see the doc comment.
        //
        // This is the load-bearing line of the whole function: under ConPTY a
        // client's own mouse DECSET bytes never reach the terminal (conhost
        // absorbs them), so the terminal's mouse registration is driven purely
        // by this console flag, which conhost mirrors outward as
        // `\x1b[?1003;1006h` / `\x1b[?1003;1006l`.
        let hin = GetStdHandle(STD_INPUT_HANDLE);
        if !hin.is_null() && hin != (-1isize) as *mut std::ffi::c_void {
            let mut mode: u32 = 0;
            if GetConsoleMode(hin, &mut mode) != 0 && mode & 0x0010 == 0 {
                SetConsoleMode(hin, mode | 0x0010);
            }
        }
    }
    if write_decset_registration {
        use std::io::Write;
        let mut out = io::stdout().lock();
        let _ = out.write_all(MOUSE_ENABLE);
        let _ = out.flush();
    }
}

#[cfg(not(windows))]
pub fn send_mouse_keepalive() {
    // Unix terminals keep the registration from crossterm's startup
    // EnableMouseCapture; no keep-alive needed.
}

// ─── Public API ──────────────────────────────────────────────────────────────

/// Returns `true` when the current process appears to run inside an SSH session.
pub fn is_ssh_session() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some()
        || std::env::var_os("SSH_CLIENT").is_some()
        || std::env::var_os("SSH_TTY").is_some()
}

/// Returns `true` when the terminal sends VT mouse sequences through ConPTY
/// input instead of native MOUSE_EVENT INPUT_RECORDs.
///
/// JetBrains IDEs (IntelliJ, Rider, etc.) use JediTerm, which writes VT
/// mouse escape sequences to the ConPTY input pipe.  ConPTY does NOT
/// translate these into MOUSE_EVENT records, so crossterm's
/// ReadConsoleInputW-based reader never sees them as mouse events.  The raw
/// VT bytes leak through as KEY_EVENT records and end up echoed as garbled
/// text in the active pane.
///
/// The fix: use the same VT input parser as SSH sessions to properly decode
/// X10/SGR mouse sequences from stdin.
pub fn needs_vt_input() -> bool {
    vt_input_forced(std::env::var("PSMUX_VT_INPUT").ok().as_deref())
        || is_ssh_session()
        || std::env::var("TERMINAL_EMULATOR")
            .map_or(false, |v| v.contains("JetBrains"))
        // WezTerm on Windows is a ConPTY-based VT terminal that writes VT mouse
        // escape sequences to the ConPTY input pipe, exactly like JediTerm.
        // ConPTY does not translate these into MOUSE_EVENT records, so without
        // the VT input parser the raw SGR bytes (e.g. "\x1b[<35;..M") leak
        // through as KEY_EVENT text into the active pane. Detect WezTerm via the
        // env vars it always sets and route it through the VT input path.
        || std::env::var("TERM_PROGRAM").map_or(false, |v| v == "WezTerm")
        || std::env::var_os("WEZTERM_PANE").is_some()
        // Alacritty on Windows (#787) is the same kind of host: it writes keys
        // to the ConPTY as VT bytes and has no win32-input-mode. On the console
        // route conhost turns its Ctrl+J (0x0a) into Ctrl+Enter, so a C-j prefix
        // never arms (the VT parser reads 0x0a as C-j, #642), and the colour
        // query drain gets no settle window, so the torn tail of a late reply
        // reaches the pane as `55` and Alt+\ (#646). Alacritty sets no
        // TERM_PROGRAM. The variable it always sets on Windows is
        // ALACRITTY_LOG (alacritty/src/logging.rs:204, v0.17.0), since
        // ALACRITTY_WINDOW_ID is set on Unix only.
        || std::env::var_os("ALACRITTY_LOG").is_some()
}

/// `PSMUX_VT_INPUT=1` puts the client on the VT input route on any host
/// (issue #766).
///
/// A host that writes VT text into the client's pseudoconsole (node-pty,
/// xterm.js web front ends, anything that is not Windows Terminal's
/// win32-input-mode) loses the paste boundaries on the console input route:
/// conhost strips `ESC[200~` and `ESC[201~` and hands over plain key records,
/// identical to typed ones, so a CR written right after a paste can only be
/// told apart by timing. With VT input on, conhost passes the markers
/// through and the VT parser forwards the paste exactly as written, the way
/// tmux's `tty_keys_paste` does. Measured with the reporter's probe: paste
/// at +14 ms in one piece, a CR written 50 ms later after `ESC[201~`.
/// Windows Terminal is not a candidate: it writes win32-input-mode key
/// reports, which only the console input route decodes.
pub(crate) fn vt_input_forced(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("on") | Some("true") | Some("yes")
    )
}

/// Returns `true` when the client runs in a ConEmu console. ConEmu sets
/// `ConEmuPID` (the PID of the ConEmu GUI) for every process it starts
/// (conemu.github.io/en/ConEmuEnvironment.html); Cmder is ConEmu too.
pub fn is_conemu_host() -> bool {
    std::env::var_os("ConEmuPID").is_some()
}

/// Whether the client asks the host terminal for bracketed paste
/// (`ESC[?2004h`).
///
/// tmux asks whenever the outer terminal has the `Enbp` capability
/// (`tty_start_tty`, tty.c:372-373, from the bpaste feature), and it can,
/// because its input reader always decodes the markers (`ESC[200~` and `ESC[201~` in the
/// key table, tty-keys.c:212-213). psmux decodes them only on the VT input
/// route and the pipe route. On the console route that is fine under ConPTY,
/// where conhost strips the markers before the client reads its input (see
/// `vt_input_forced`), but ConEmu has no ConPTY: it writes the paste into the
/// real console with `WriteConsoleInput`, markers included, as plain key
/// records. The client forwarded them as keys, so a paste of `Hello` reached
/// the pane as ESC, `[200~Hello`, ESC, `[201~`, and PowerShell showed
/// `200~Hello201~` (#902). Measured in ConEmu 230724.
///
/// Putting ConEmu on the VT input route would decode them, but there the real
/// console re-encodes each key record as legacy VT, so Ctrl+Enter becomes
/// 0x0a (C-j, a C-j prefix), Ctrl+Backspace becomes 0x1f (C-_) and
/// Shift+Enter becomes a plain CR, all of which the console route keeps
/// apart. So ConEmu stays on the console route and is not asked for the
/// markers: the paste arrives as typed keys, which the client's paste
/// detection already sends to the pane as one paste.
pub(crate) fn host_bracketed_paste(decodes_markers: bool, conemu: bool) -> bool {
    decodes_markers || !conemu
}

/// Returns the Windows build number (e.g. 19045 for Win10 22H2, 22631 for
/// Win11 23H2).  Returns `None` on non-Windows or if the query fails.
#[cfg(windows)]
pub fn windows_build_number() -> Option<u32> {
    // Test/escape-hatch override: force a specific build number so mouse-over-SSH
    // gating (issue #457) can be exercised on any host, and so a user on a build
    // with a broken ConPTY mouse path can pin it low to keep mouse disabled.
    if let Ok(v) = std::env::var("PSMUX_FAKE_WIN_BUILD") {
        if let Ok(n) = v.trim().parse::<u32>() {
            return Some(n);
        }
    }
    #[repr(C)]
    struct OSVERSIONINFOW {
        os_version_info_size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform_id: u32,
        sz_csd_version: [u16; 128],
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
    }
    let mut info: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
    info.os_version_info_size = std::mem::size_of::<OSVERSIONINFOW>() as u32;
    let status = unsafe { RtlGetVersion(&mut info) };
    if status == 0 { Some(info.build) } else { None }
}

#[cfg(not(windows))]
pub fn windows_build_number() -> Option<u32> {
    None
}

/// Minimum Windows build whose ConPTY safely round-trips VT mouse over SSH.
///
/// Builds below this (Win10 and early Win11) either drop SGR mouse DECSET on
/// the way out or, worse, fast-fail conhost's input VT parser when an SGR
/// mouse report (`\x1b[<…M`) arrives — a 0xc0000409 stack-buffer-overrun that
/// tears down the ConPTY and kills the pane process (issue #457).
pub const CONPTY_MOUSE_MIN_BUILD: u32 = 22523;

/// Environment override for the build gate (issue #573).
///
/// The gate below is deliberately conservative: it refuses mouse on every build
/// under [`CONPTY_MOUSE_MIN_BUILD`], while the crash that motivated it was only
/// ever measured on Win10-era conhost (19041/19045).  Later ConPTY generations
/// that still do not forward the DECSET, Windows Server 2022 (20348) being the
/// reported case, relied entirely on the bypass write that the gate removes,
/// so they lost mouse outright with no way to get it back.
///
/// `PSMUX_FORCE_MOUSE=1` re-enables mouse on such a host; `=0` pins it off on a
/// modern build whose conhost misbehaves.  Unset keeps the build check.
pub const FORCE_MOUSE_ENV: &str = "PSMUX_FORCE_MOUSE";

/// Parses [`FORCE_MOUSE_ENV`] into an explicit yes/no.  Unset, empty, or
/// unrecognised values yield `None`, meaning "fall back to the build check"
/// rather than silently picking a side.
pub fn forced_mouse_setting() -> Option<bool> {
    let raw = std::env::var(FORCE_MOUSE_ENV).ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// Returns `true` only when this host's ConPTY can safely accept VT mouse
/// input over SSH.  When the build is unknown we err on the side of **not**
/// enabling mouse: a non-functional mouse is acceptable, a crashed session is
/// not (issue #457).
///
/// [`FORCE_MOUSE_ENV`] overrides the build check in both directions (#573).
pub fn conpty_mouse_supported() -> bool {
    if let Some(forced) = forced_mouse_setting() {
        return forced;
    }
    windows_build_number().map_or(false, |b| b >= CONPTY_MOUSE_MIN_BUILD)
}

/// Does this host need the Win32 `MOUSE_EVENT` record bypass for mouse events
/// other than the wheel (issue #597 follow up)?
///
/// [`CONPTY_MOUSE_MIN_BUILD`] documents an INPUT direction defect: below that
/// build conhost's inbound VT parser does not hand an SGR mouse report
/// (`\x1b[<…M`) written into a ConPTY input pipe to the child.  psmux writes
/// exactly such a report into every pane (`write_mouse_to_pty`), so on those
/// builds the pipe channel is dead and the only thing that reaches the child is
/// the Win32 record psmux injects with `WriteConsoleInputW`.  That record
/// channel was wheel only ("fixes #277"), so an application that reads records
/// (crossterm, Bubble Tea, PSReadLine, a native Win32 TUI) got the wheel on
/// Windows 10 and nothing else: no clicks, no releases, no drags.
///
/// The reporter measured both halves on real 19045 (#597): a crossterm app
/// received every wheel notch through the record bypass, while a node child
/// waiting on VT bytes received nothing at all.  Widening the record channel on
/// these builds cannot deliver twice, because the pipe write that would be the
/// other copy is precisely what conhost drops there.
///
/// Deliberately NOT routed through [`forced_mouse_setting`].
/// `PSMUX_FORCE_MOUSE` is about the CLIENT to terminal direction (whether psmux
/// may write mouse DECSET out over SSH); this is a property of the pane's
/// conhost in the opposite direction, and the two are independent.  An unknown
/// build answers `false`, keeping today's behaviour rather than guessing.
///
/// `PSMUX_FAKE_WIN_BUILD` moves the answer for diagnostics and tests, since the
/// branch is otherwise unreachable on a modern host.
pub fn conpty_needs_mouse_record_bypass() -> bool {
    windows_build_number().map_or(false, |b| b < CONPTY_MOUSE_MIN_BUILD)
}

/// Does the pane's console host drop the SGR mouse report psmux writes into
/// the pane's input pipe? (#1092)
///
/// [`conpty_needs_mouse_record_bypass`] answers from the build number, which
/// describes the inbox conhost only. A pane opened on the console host the
/// user pointed `PSMUX_CONPTY_DIR` at (OpenConsole) gets the pipe report on any
/// build, and with the app's VT input off that host turns it into a record
/// itself, as a current inbox conhost does. The record psmux injects on those
/// builds is then a second copy: on 19045 with OpenConsole 1.24, a record
/// reader got 3 notches as 6 wheel records, 1 click as 2 presses and 2
/// releases, and 1 drag as 2 presses and 16 moves for 8 steps. With VT input
/// on the host hands the report over as text, so the record stays the app's
/// only copy there, and the channel itself is unchanged.
pub fn pane_host_drops_mouse_report() -> bool {
    host_drops_mouse_report(windows_build_number(), pane_host_is_supplied())
}

/// [`pane_host_drops_mouse_report`] with its two facts supplied, so the table
/// can be pinned by unit tests on any host.
pub fn host_drops_mouse_report(build: Option<u32>, supplied_host: bool) -> bool {
    !supplied_host && build.is_some_and(|b| b < CONPTY_MOUSE_MIN_BUILD)
}

#[cfg(windows)]
fn pane_host_is_supplied() -> bool {
    crate::input::pane_host_is_supplied()
}

#[cfg(not(windows))]
fn pane_host_is_supplied() -> bool {
    false
}

/// Server-wide last-resort override for the #598 wheel gate (issue #613,
/// the shape proposed by PR #614).
///
/// The durable half of #613 is `window_ops::wheel_auth`: a pane that ever
/// satisfied a mouse signal keeps its authorization for as long as the process
/// that earned it lives, so a child's `SetConsoleMode` can no longer revoke
/// it.  This env var is for the residue the latch cannot reach — a pane whose
/// application asked through NEITHER signal at any point in its life, which is
/// reachable when conhost swallows an app's DECSET before psmux ever parses it
/// and the app is in libuv raw mode so the console bit is off as well.
///
/// The narrower and preferred spelling is the pane option
/// `set-option -p -t %N @mouse-force on`, which is the scope the #598 damage is
/// decided at.  This one is kept because a user with many such panes should not
/// have to set it on each, and because it is what the reporter of #613 built
/// and tested on the affected machine.
///
/// Because it is server wide it re-exposes the #598 damage for panes that
/// genuinely do not read the mouse: htop reads the raw report as keystrokes and
/// fills its search prompt with the digits.  It stays opt-in and off by default
/// for exactly that reason.
///
/// Deliberately NOT routed through [`forced_mouse_setting`], for the same
/// reason [`conpty_needs_mouse_record_bypass`] is not: `PSMUX_FORCE_MOUSE` is
/// the CLIENT to terminal direction (may psmux write mouse DECSET out), while
/// this is whether a report psmux ALREADY holds may be delivered into a pane.
pub const FORCE_WHEEL_ENV: &str = "PSMUX_FORCE_WHEEL";

/// Whether [`FORCE_WHEEL_ENV`] authorizes the wheel past the #598 gate.
///
/// Accepts the same spellings as [`forced_mouse_setting`], but collapses to a
/// plain `bool`: there is no third state to express, since "keep the gate" is
/// already what every non-affirmative value means.
pub fn wheel_gate_forced() -> bool {
    std::env::var(FORCE_WHEEL_ENV).map_or(false, |raw| {
        matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
    })
}

/// Whether the local-console keep-alive may re-assert `ENABLE_MOUSE_INPUT`
/// on this host (issue #597).
///
/// Under ConPTY a client's own mouse DECSET bytes never reach the terminal:
/// conhost absorbs `\x1b[?1000h`/`1002h`/`1003h`/`1006h` written to stdout
/// (by `WriteFile` on the raw handle just as much as by `WriteConsoleW`) and
/// mirrors mouse state outward on its own, from the Win32 `ENABLE_MOUSE_INPUT`
/// flag, as `\x1b[?1003;1006h` / `\x1b[?1003;1006l`.  That console flag is
/// therefore the ONLY registration channel a local client has, and crossterm
/// already sets it at startup on every Windows build (`EnableMouseCapture`
/// answers `is_ansi_code_supported() == false`, so it always takes the
/// `SetConsoleMode` path).
///
/// Windows Terminal drops a long-lived local client's registration on its own
/// (see the keep-alive doc comment).  Gating the restore behind
/// [`conpty_mouse_supported`] therefore protected nothing — the session had
/// been running with mouse reporting on since startup anyway — while making
/// that loss PERMANENT on every build below [`CONPTY_MOUSE_MIN_BUILD`].  Once
/// the terminal is told `\x1b[?1003;1006l` it falls back to alternate-scroll
/// and turns the wheel into Up/Down arrow keys, which psmux then forwards into
/// the pane; that is the "scroll wheel is sending arrow keys" report.
///
/// The issue #457 hazard is unrelated to this flag: it is about SGR reports
/// arriving as VT bytes on the ConPTY INPUT pipe, which only the VT input path
/// (`send_mouse_enable`) feeds.  `PSMUX_FORCE_MOUSE=0` still turns the whole
/// keep-alive off for anyone who needs mouse pinned dead.
pub fn keepalive_reasserts_mouse_input() -> bool {
    forced_mouse_setting() != Some(false)
}

/// Unified input source — abstracts over crossterm (local) and SSH VT (remote).
///
/// # Usage
/// ```ignore
/// let input = InputSource::new(is_ssh)?;
/// loop {
///     if let Some(evt) = input.read_timeout(Duration::from_millis(50))? {
///         match evt { /* … */ }
///     }
/// }
/// ```
/// How long a bare Escape is held back waiting for the key a terminal sent
/// along with it.
///
/// This is the local-path twin of the SSH reader's escape timeout, and it is
/// the same idea as tmux's `escape-time`: `tty-keys.c` treats a lone `\033`
/// with nothing behind it as a *partial* key and arms a timer, delivering a
/// plain Escape only when that timer fires.  50 ms matches what the SSH path
/// has used since #397.
///
/// It is a CEILING, not the wait itself: the wait is `escape-time` capped at
/// this value (see [`escape_wait_ms`]), and on the console route an Escape
/// that is a real key press is not held at all (see
/// [`EscCoalesce::feed_with`]).
pub(crate) const ESC_COALESCE_MS: u64 = 50;

/// The server's `escape-time`, pushed to the client with every state frame.
/// Until the first frame arrives it reads as the default.
static ESCAPE_TIME_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(crate::types::DEFAULT_ESCAPE_TIME_MS);

/// Record the server's `escape-time` (client side).
pub fn set_escape_time(ms: u64) {
    ESCAPE_TIME_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
}

/// How long an ambiguous Escape may be held: tmux's rule, `escape-time` with
/// 0 read as 1 ms (tty-keys.c: `if (delay == 0) delay = 1`), capped at
/// [`ESC_COALESCE_MS`] so a large escape-time (tmux 3.4's old 500 ms default)
/// never turns into a half second hold.  The default is tmux 3.5's 10 ms
/// ([`crate::types::DEFAULT_ESCAPE_TIME_MS`]).
pub fn escape_wait_ms() -> u64 {
    escape_wait_for(ESCAPE_TIME_MS.load(std::sync::atomic::Ordering::Relaxed))
}

/// [`escape_wait_ms`] for a given `escape-time`, without the global.
pub(crate) fn escape_wait_for(escape_time_ms: u64) -> u64 {
    escape_time_ms.clamp(1, ESC_COALESCE_MS)
}

/// Ceiling on the Escape wait of the console VT input path (SSH), issue #1139.
///
/// Over a network the bytes of one terminal report can arrive with a real
/// pause between them, which is the case `escape-time` exists for, so this
/// path honours the option the way tmux does (tty-keys.c has no ceiling at
/// all) instead of capping it at the local [`ESC_COALESCE_MS`].  A user on a
/// jittery link can then set `escape-time 200` and have it mean 200.  The
/// ceiling only keeps a stray huge value from freezing the Escape key.  The
/// default (10 ms) is the same here as on the local path, so nobody's Escape
/// gets slower unless they raise the option.
pub(crate) const SSH_ESCAPE_CEILING_MS: u64 = 1000;

/// [`escape_wait_ms`] for the console VT input path (SSH).
pub fn ssh_escape_wait_ms() -> u64 {
    ssh_escape_wait_for(ESCAPE_TIME_MS.load(std::sync::atomic::Ordering::Relaxed))
}

/// [`ssh_escape_wait_ms`] for a given `escape-time`, without the global.
pub(crate) fn ssh_escape_wait_for(escape_time_ms: u64) -> u64 {
    escape_time_ms.clamp(1, SSH_ESCAPE_CEILING_MS)
}

/// How long after a timed out Escape the rest of an SGR mouse report is still
/// recognised as that report's tail rather than typed text (issue #1139).
///
/// When a network pause lands right after the `ESC` of `ESC[<35;74;39M`, the
/// Escape has to go out once `escape-time` is up: nothing can tell it from an
/// Escape key press yet.  The `[<35;74;39M` that turns up afterwards used to be
/// typed into the pane as eleven characters.  A person does not type `[<`,
/// three numbers and an `M` right after an Escape, so a run of exactly that
/// shape inside this window is decoded as the mouse event it is.  Anything
/// else is replayed as the text it was, so no keystroke is lost; the only
/// cost is that a `[` typed within this window after an Escape waits for the
/// next character (or `escape-time`) before it goes out.
pub(crate) const LATE_MOUSE_TAIL_MS: u64 = 1000;

/// How far a run of characters that started with `[` right after a timed out
/// Escape has got towards being an SGR mouse report's tail `[<b;x;yM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MouseTail {
    /// Could still become one: keep holding.
    Partial,
    /// A whole `[<b;x;y` followed by `M` or `m`.
    Complete,
    /// Cannot be one: replay it as text.
    Invalid,
}

/// Classify `s` (which starts with `[`) as a possible SGR mouse tail.
/// Each of the three numbers is 1 to 4 digits.
pub(crate) fn sgr_mouse_tail_state(s: &str) -> MouseTail {
    let b = s.as_bytes();
    if b.first() != Some(&b'[') {
        return MouseTail::Invalid;
    }
    if b.len() == 1 {
        return MouseTail::Partial;
    }
    if b[1] != b'<' {
        return MouseTail::Invalid;
    }
    let mut seps = 0usize;
    let mut digits = 0usize;
    for (i, &c) in b.iter().enumerate().skip(2) {
        match c {
            b'0'..=b'9' => {
                digits += 1;
                if digits > 4 {
                    return MouseTail::Invalid;
                }
            }
            b';' => {
                if digits == 0 || seps == 2 {
                    return MouseTail::Invalid;
                }
                seps += 1;
                digits = 0;
            }
            b'M' | b'm' => {
                return if i == b.len() - 1 && seps == 2 && digits > 0 {
                    MouseTail::Complete
                } else {
                    MouseTail::Invalid
                };
            }
            _ => return MouseTail::Invalid,
        }
    }
    MouseTail::Partial
}

/// Ceiling on the parameter bytes collected for one `CSI` sequence.  A real
/// key sequence is a handful of bytes; anything longer is a stream that merely
/// starts like one, and must not keep the held Escape alive indefinitely.
pub(crate) const CSI_MAX_PARAM_LEN: usize = 32;

/// How close behind an ordinary character a `[` has to arrive before it is read
/// as more of that character's run rather than the opening of an extended key.
///
/// A console hands over a pasted clipboard in one burst of character records,
/// exactly the shape an unparsed `CSI u` sequence arrives in, so a paste that
/// happens to contain the characters `[13;2u` would otherwise be decoded into a
/// Shift+Enter and six characters of the user's own text would vanish.  What
/// tells the two apart is what comes IN FRONT of the `[`: the console dropped
/// the sequence's ESC, so a real sequence opens its burst, while inside a paste
/// the `[` follows the characters before it by microseconds.
///
/// 20 ms is the same window the client's paste detector uses (`src/client.rs`),
/// and is far longer than the gap inside any burst and far shorter than the gap
/// between two keys a person pressed.
pub(crate) const TEXT_BURST_MS: u64 = 20;

/// How long a CR keeps looking for the LF that completes it (issue #598).
///
/// A pasted CRLF is one line ending, so the LF must not decode as `C-j` and end
/// the client's text run.  The two bytes routinely arrive in different console
/// reads when sshd's ConPTY hands over a fragmented paste, measured at gaps of
/// 20 ms and more, so [`TEXT_BURST_MS`] cannot decide this pair and the window
/// has to be much wider than a burst.
///
/// It is bounded at all only to keep issue #642 honest: a `C-j` pressed a
/// moment after Enter still decodes.  A CR and an LF genuinely typed this close
/// together are indistinguishable from a line ending on a byte stream, the same
/// unavoidable collision #642 records for Ctrl+J and Ctrl+Enter, and a pasted
/// CRLF is the overwhelmingly more common of the two.
pub(crate) const CRLF_PAIR_MS: u64 = 250;

/// Folds a bare Escape that is immediately followed by Enter into one
/// `Alt+Enter` event (issue #611).
///
/// Windows Terminal, VS Code's xterm.js and the `sendInput` keybinding that
/// Claude Code's `/terminal-setup` installs all encode Shift+Enter as the two
/// bytes `1b 0d`.  ConPTY's input parser normally hands those over as a single
/// `VK_RETURN` record carrying `LEFT_ALT_PRESSED`, but when the pair lands in
/// two separate reads (which is exactly what a loaded host produces) it emits
/// an Escape record and an Enter record instead.  Forwarding those two as
/// independent keys makes a readline style child see a lone ESC (cancel)
/// followed by CR (submit) rather than a newline.
///
/// tmux solves the same problem in `tty_keys_next`: `\033` followed by another
/// byte becomes that key with `KEYC_META` (one key, two bytes consumed), and
/// `input_key_write` then emits the `\033` prefix and the key's own bytes back
/// to back.  `encode_key_event` already turns `Alt+Enter` into a single
/// `\x1b\r`, so producing one merged event is all that is needed here.
///
/// It is also where an EXTENDED KEY is put back together, for a related but
/// distinct reason.  A terminal that encodes Shift+Enter as `CSI 13;2u` — the
/// modifyOtherKeys / fixterms "CSI u" form, which is what `set -s
/// extended-keys` asks a terminal for and what a Windows Terminal `sendInput`
/// keybinding writes — hands psmux nothing but literal characters: conhost's
/// input parser does not know `CSI u`, so it flushes the unrecognised sequence
/// into the console input buffer one `KEY_EVENT` per byte.  Measured under
/// Windows Terminal on Windows 11 26200 with `examples/csi_u_diag.rs`, which
/// reads the records straight from the console, one press of Shift+Enter
/// delivers seven of them in a single `ReadConsoleInputW`:
///
/// ```text
///   DOWN vk=0x00 scan=0x00 uChar=0x001b        <- ESC
///   DOWN vk=0x00 scan=0x00 uChar=0x005b  '['
///   DOWN vk=0x00 scan=0x00 uChar=0x0031  '1'
///   DOWN vk=0x00 scan=0x00 uChar=0x0033  '3'
///   DOWN vk=0x00 scan=0x00 uChar=0x003b  ';'
///   DOWN vk=0x00 scan=0x00 uChar=0x0032  '2'
///   DOWN vk=0x00 scan=0x00 uChar=0x0075  'u'
/// ```
///
/// and the ESC does not survive the trip: with no virtual key code to name it
/// and a `uChar` inside the control range, crossterm sends that record to
/// `ToUnicodeEx`, which answers nothing for a synthesised record, and the event
/// is discarded (`event/sys/windows/parse.rs`).  So psmux is handed six bare
/// characters, its paste heuristic sees three or more ASCII characters inside
/// 20 ms and bundles them into a bracketed paste, and the child application
/// receives the TEXT `[13;2u` instead of a newline.
///
/// The `[` is therefore the only introducer left to work with, and the batch is
/// what makes that safe: every byte of the sequence is ALREADY in the queue
/// when the `[` is handed over, so [`recover_csi_u`] pulls without ever
/// waiting.  A `[` a person typed has nothing behind it, the pull comes back
/// empty on the first try, and the character goes straight through — no hold,
/// no added latency on a character that is ordinary in every editor.
///
/// tmux never has this problem, because it reads its client tty as bytes and
/// parses the sequence itself in `tty-keys.c`.  Reassembly is unconditional
/// there and here: `extended-keys` governs what tmux WRITES to a pane, never
/// what it accepts from the terminal.
pub struct EscCoalesce {
    /// When the held Escape arrived.  `None` when nothing is held.
    pending: Option<Instant>,
    /// Events that have to be handed out before more are read, used when a
    /// held Escape has to be released in front of the key that ended its
    /// window.
    queue: VecDeque<Event>,
    /// Off on Unix: crossterm's own VT parser already folds `\x1b\r` into
    /// Alt+Enter there, so holding Escape back would only add latency.
    enabled: bool,
    /// Length of the hold window.  `None` follows the live `escape-time`
    /// ([`escape_wait_ms`]); tests pin it with [`EscCoalesce::with_window`].
    window: Option<Duration>,
    /// When the last ordinary character was handed to the client as text.
    /// A `[` arriving within [`TEXT_BURST_MS`] of one is part of that run,
    /// which is to say a paste, and never opens an extended key.
    last_text: Option<Instant>,
}

impl EscCoalesce {
    pub fn new(enabled: bool) -> Self {
        EscCoalesce {
            pending: None,
            queue: VecDeque::new(),
            enabled,
            window: None,
            last_text: None,
        }
    }

    /// A coalescer with a fixed hold window instead of the live
    /// `escape-time`, so tests do not depend on (or race over) the global.
    pub fn with_window(enabled: bool, window: Duration) -> Self {
        EscCoalesce { window: Some(window), ..EscCoalesce::new(enabled) }
    }

    fn window(&self) -> Duration {
        self.window
            .unwrap_or_else(|| Duration::from_millis(escape_wait_ms()))
    }

    /// True when a character was handed on as text so recently that whatever
    /// follows is still the same run: a paste, not a key.
    fn in_text_burst(&self, now: Instant) -> bool {
        self.last_text.is_some_and(|t| {
            now.saturating_duration_since(t) < Duration::from_millis(TEXT_BURST_MS)
        })
    }

    /// Remember that `ev` left here as text, so the character behind it is
    /// read as more of the same run.
    fn note_text(&mut self, ev: &Event, now: Instant) {
        if let Event::Key(k) = ev {
            if matches!(k.code, KeyCode::Char(_))
                && matches!(k.kind, KeyEventKind::Press | KeyEventKind::Repeat)
            {
                self.last_text = Some(now);
            }
        }
    }

    fn escape_event() -> Event {
        make_key(KeyCode::Esc, KeyModifiers::empty())
    }

    /// Feed one event straight from the terminal, with no way to look ahead.
    ///
    /// Extended keys cannot be recovered through this entry point — see
    /// [`EscCoalesce::feed_with`], which is what the live input source calls.
    pub fn feed(&mut self, ev: Event, now: Instant) -> Option<Event> {
        self.feed_with(ev, now, || None)
    }

    /// Feed one event, with `pull` offering whatever the terminal has ALREADY
    /// delivered.
    ///
    /// `pull` must never wait: it returns the next event if one is queued and
    /// `None` the moment nothing is, which is what lets a `[` that opens an
    /// extended key be told apart from a `[` a person typed without holding
    /// either of them back.
    ///
    /// Returns the event the client should see, or `None` when the event was
    /// absorbed: a bare Escape now being held, the key release belonging to
    /// one, or a whole sequence that resolved to nothing.
    pub fn feed_with<F>(&mut self, ev: Event, now: Instant, pull: F) -> Option<Event>
    where
        F: FnMut() -> Option<Event>,
    {
        if !self.enabled {
            return Some(ev);
        }
        // The release of the very Escape being held is not "another key" and
        // must not close the window.
        if self.pending.is_some() {
            if let Event::Key(k) = &ev {
                if k.kind == KeyEventKind::Release && matches!(k.code, KeyCode::Esc) {
                    return None;
                }
            }
        }
        // A `[` that follows text by microseconds belongs to that text: a
        // pasted clipboard reaches a console as the same burst of character
        // records an unparsed sequence does, and the user's own characters
        // must not be eaten by a decoder.  A real sequence opens its burst,
        // because the console dropped the ESC in front of it.
        let in_text_burst = self.in_text_burst(now);
        match ev {
            // `[` may be the second byte of an extended key whose ESC the
            // console dropped.  Everything else of the sequence is already in
            // the queue, so this decides itself immediately.
            Event::Key(k)
                if matches!(k.code, KeyCode::Char('['))
                    && !in_text_burst
                    && !k
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && matches!(k.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
            {
                match recover_csi_u(pull) {
                    // The sequence was real, so a held Escape was its
                    // introducer and goes with it.
                    Recovered::Key(out) => {
                        self.pending = None;
                        Some(out)
                    }
                    Recovered::Consumed => {
                        self.pending = None;
                        None
                    }
                    // Not a sequence.  Hand back the `[`, everything pulled
                    // behind it and any held Escape, in arrival order.
                    Recovered::Raw(rest) => {
                        let had_escape = self.pending.take().is_some();
                        // All of this leaves as text, so the run goes on.  A
                        // decoded key deliberately does NOT count: two presses
                        // of a held key must both still decode.
                        self.last_text = Some(now);
                        self.queue.push_back(Event::Key(k));
                        self.queue.extend(rest);
                        if had_escape {
                            Some(Self::escape_event())
                        } else {
                            self.queue.pop_front()
                        }
                    }
                }
            }
            // ESC then Enter: the pair every terminal that cannot encode a
            // modified Enter falls back to.  Merge into one Alt+Enter, the
            // way tmux merges `\033` + byte into a META key.  Ctrl+Enter is
            // left alone because it has its own byte (0x0a) and must not
            // gain a spurious Alt.
            Event::Key(k)
                if self.pending.is_some()
                    && matches!(k.code, KeyCode::Enter)
                    && matches!(k.kind, KeyEventKind::Press | KeyEventKind::Repeat)
                    && !k.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.pending = None;
                let mut merged = k;
                merged.modifiers.insert(KeyModifiers::ALT);
                merged.kind = KeyEventKind::Press;
                Some(Event::Key(merged))
            }
            // A bare Escape.  Whether it can be ambiguous at all depends on
            // what the console has ALREADY queued behind it (issue #841 follow
            // up, measured through a real pseudoconsole on 26200):
            //
            //   * a key a person pressed reaches the console as a DOWN record
            //     on its own, Windows Terminal's win32-input-mode report and a
            //     classic console window alike.  Its UP follows only when the
            //     key is let go, tens of milliseconds later, so at this point
            //     nothing is queued behind it.  Nothing can be merged into a
            //     key press, so it goes out now, with no hold.
            //   * an Escape the console synthesised from a VT byte (a host
            //     writing `1b 0d` for Shift+Enter, #611) arrives as a DOWN and
            //     UP pair in the same read, and a pair written in one
            //     WriteConsoleInput call has its partner queued too.  That is
            //     the case the hold exists for, so it keeps its window, which
            //     now follows `escape-time` like tmux's own (tty-keys.c).
            Event::Key(k)
                if self.pending.is_none()
                    && matches!(k.code, KeyCode::Esc)
                    && k.modifiers.is_empty()
                    && matches!(k.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
            {
                let mut pull = pull;
                match pull() {
                    None => Some(Event::Key(k)),
                    Some(next) => {
                        self.pending = Some(now);
                        self.feed_with(next, now, pull)
                    }
                }
            }
            other => {
                self.note_text(&other, now);
                if self.pending.take().is_some() {
                    self.queue.push_back(other);
                    Some(Self::escape_event())
                } else {
                    Some(other)
                }
            }
        }
    }

    /// Milliseconds left on the held Escape, `None` when nothing is held.
    pub fn deadline_ms(&self, now: Instant) -> Option<u64> {
        self.pending.map(|t| {
            self.window()
                .saturating_sub(now.saturating_duration_since(t))
                .as_millis() as u64
        })
    }

    /// Release a held Escape whose window has run out.
    pub fn expire(&mut self, now: Instant) -> Option<Event> {
        match self.pending {
            Some(t) if now.saturating_duration_since(t) >= self.window() => {
                self.pending = None;
                Some(Self::escape_event())
            }
            _ => None,
        }
    }

    /// Take the next already-decided event, if any.
    pub fn pop(&mut self) -> Option<Event> {
        self.queue.pop_front()
    }
}

/// What a frame wake owes the caller before it returns (#658).
///
/// `read_timeout`'s loop ends with an `esc.expire()`, and that expire is the
/// ONLY thing that releases a lone Escape once its coalescing window is up. A
/// frame wake leaves the loop through an early `return`, so it used to jump
/// straight over it: while frames kept arriving the held Escape had no way out
/// at all. Factored out of the match arm so the decision can be exercised with
/// no console and no clock of its own - see
/// `tests-rs/test_issue658_frame_wake_escape.rs`.
pub fn frame_wake_release(esc: &mut EscCoalesce, now: Instant) -> Option<Event> {
    esc.expire(now)
}

/// Waking the client's input wait when a frame lands, not when a timer expires.
///
/// The client loop has two things to wait for, console input and a frame off
/// the socket, and `crossterm::event::poll` can only wait for the first. So the
/// frame was the one it could not block on: a frame that arrived just after the
/// wait began sat unread until the poll interval expired.
///
/// Measured with `pty_trace`, from the socket reader finishing a frame line
/// (`c`) to the main loop taking it (`d`), 40 single keystrokes into a raw echo
/// child:
///
///   before   median 0.737ms   p90 1.330ms   p99 5.015ms   max 5.494ms
///   after    median 0.086ms   p90 0.136ms   p99 0.235ms   max 1.546ms
///
/// The tail is the interesting half: before, a frame that missed the wait paid
/// whatever interval the loop had chosen, which is why the first key after a
/// pause felt slower than keys typed during a burst.
///
/// The fix is a Windows auto-reset event that the socket reader thread signals,
/// waited on together with `CONIN$` through `WaitForMultipleObjects`. Both
/// handles are process-wide singletons, created once and never closed.
///
/// If either handle cannot be obtained the module reports "no wake available"
/// and `read_timeout` falls back to plain `crossterm::event::poll`, which is
/// exactly the old behaviour.
#[cfg(windows)]
pub mod frame_wake {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateEventW(attrs: *mut c_void, manual: i32, initial: i32, name: *const u16) -> *mut c_void;
        fn SetEvent(h: *mut c_void) -> i32;
        fn WaitForMultipleObjects(count: u32, handles: *const *mut c_void, all: i32, ms: u32) -> u32;
        fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32;
        // Signature matches the declaration in `platform.rs` exactly. Two
        // `extern` blocks in one crate that name the same symbol with different
        // types is a `clashing_extern_declarations` warning, and the pointer
        // mutability and `isize` return are the shape already in use.
        fn CreateFileW(
            file_name: *const u16,
            desired_access: u32,
            share_mode: u32,
            security_attributes: *const c_void,
            creation_disposition: u32,
            flags_and_attributes: u32,
            template_file: *const c_void,
        ) -> isize;
    }

    const WAIT_OBJECT_0: u32 = 0;
    const INVALID_HANDLE_VALUE: isize = -1;

    /// Auto-reset event, signalled once per frame that lands on the socket.
    static WAKE: OnceLock<usize> = OnceLock::new();
    /// A waitable handle to this process's console input buffer.
    static CONIN: OnceLock<usize> = OnceLock::new();

    fn wake_handle() -> Option<*mut c_void> {
        let h = *WAKE.get_or_init(|| {
            // manual = 0 (auto-reset): the wait itself clears it, so a frame
            // that lands between two waits still wakes exactly one of them.
            let h = unsafe { CreateEventW(std::ptr::null_mut(), 0, 0, std::ptr::null()) };
            h as usize
        });
        if h == 0 { None } else { Some(h as *mut c_void) }
    }

    fn conin_handle() -> Option<*mut c_void> {
        let h = *CONIN.get_or_init(|| {
            // CONIN$ always names the console input buffer, whatever stdin has
            // been redirected to, and the returned handle is waitable: it is
            // signalled while the buffer is non-empty, which is exactly the
            // condition crossterm's own poll reports.
            let name: Vec<u16> = "CONIN$\0".encode_utf16().collect();
            const GENERIC_READ: u32 = 0x8000_0000;
            const GENERIC_WRITE: u32 = 0x4000_0000;
            const FILE_SHARE_READ: u32 = 0x1;
            const FILE_SHARE_WRITE: u32 = 0x2;
            const OPEN_EXISTING: u32 = 3;
            let h = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null(),
                )
            };
            if h == INVALID_HANDLE_VALUE { 0 } else { h as usize }
        });
        if h == 0 { None } else { Some(h as *mut c_void) }
    }

    /// The waitable console input handle, for the #742 record tap
    /// and the batched reader (`console_reader`), which read the same buffer.
    pub fn conin() -> Option<*mut c_void> {
        conin_handle()
    }

    /// Block until console input is available or `ms` elapses, without
    /// reading it. `None` when there is no console handle. Used when the frame
    /// wake is off, so the read after it can still be a one record
    /// `poll(Duration::ZERO)` that the #742 tap runs in front of.
    pub fn wait_console(ms: u32) -> Option<bool> {
        let h = conin_handle()?;
        Some(unsafe { WaitForSingleObject(h, ms) } == WAIT_OBJECT_0)
    }

    /// What ended the wait.
    pub enum Woke {
        /// Console input is available; ask crossterm for it.
        Console,
        /// A frame landed; the caller should go round its loop and drain it.
        Frame,
        /// Nothing happened before the timeout.
        Timeout,
        /// No wake handles available on this process; caller must fall back.
        Unavailable,
    }

    /// Signal that a frame is ready to be picked up. Called from the client's
    /// socket reader thread. Cheap and lock free.
    pub fn signal() {
        if let Some(h) = wake_handle() {
            unsafe { SetEvent(h) };
        }
    }

    /// `PSMUX_NO_FRAME_WAKE=1` reverts to crossterm's console-only wait, which
    /// is how this is A/B'd against the same binary.
    fn disabled() -> bool {
        static OFF: OnceLock<bool> = OnceLock::new();
        *OFF.get_or_init(|| std::env::var_os("PSMUX_NO_FRAME_WAKE").is_some_and(|v| v != "0"))
    }

    /// Whether `wait` really wakes on a pushed frame: the wake is not switched
    /// off and both handles exist. Only then may an idle client wait longer
    /// than its old 16 ms poll, because only then does a frame (or a Ctrl+Break,
    /// or the socket closing) end the wait early.
    pub fn available() -> bool {
        !disabled() && conin_handle().is_some() && wake_handle().is_some()
    }

    /// Block until console input arrives, a frame lands, or `ms` elapses.
    pub fn wait(ms: u32) -> Woke {
        if disabled() {
            return Woke::Unavailable;
        }
        let (conin, wake) = match (conin_handle(), wake_handle()) {
            (Some(c), Some(w)) => (c, w),
            _ => return Woke::Unavailable,
        };
        let handles = [conin, wake];
        // all = 0: return as soon as EITHER is signalled.
        let r = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) };
        match r {
            x if x == WAIT_OBJECT_0 => Woke::Console,
            x if x == WAIT_OBJECT_0 + 1 => Woke::Frame,
            _ => Woke::Timeout,
        }
    }
}

/// No console on this platform, so nothing to wake: the client's poll ladder
/// keeps its timer.
#[cfg(not(windows))]
pub mod frame_wake {
    pub fn signal() {}
    pub fn available() -> bool { false }
}

pub enum InputSource {
    /// Local terminal — delegates to `crossterm::event`.
    Crossterm {
        /// Holds a bare Escape for `ESC_COALESCE_MS` so an ESC+CR pair split
        /// across two console reads still reaches the pane as one `\x1b\r`
        /// (issue #611).
        esc: RefCell<EscCoalesce>,
    },
    /// SSH session on Windows — reads via a background thread + VT parser.
    #[cfg(windows)]
    Ssh {
        rx: std::sync::mpsc::Receiver<Event>,
    },
}

impl InputSource {
    /// A local crossterm source with the Escape coalescer armed on Windows.
    pub fn crossterm() -> Self {
        InputSource::Crossterm {
            esc: RefCell::new(EscCoalesce::new(cfg!(windows))),
        }
    }

    /// Create a new input source.
    ///
    /// When `ssh == true` **and** running on Windows, spawns the SSH VT reader
    /// thread with raw console input.  Otherwise wraps `crossterm::event`
    /// with zero overhead.
    pub fn new(ssh: bool) -> io::Result<Self> {
        if !ssh {
            return Ok(InputSource::crossterm());
        }

        #[cfg(windows)]
        {
            match start_ssh_reader() {
                Ok(rx) => Ok(InputSource::Ssh { rx }),
                Err(e) => {
                    // Log to file instead of stderr (raw mode garbles eprintln).
                    ssh_debug_log(&format!("SSH VT input init failed: {}; falling back to crossterm", e));
                    Ok(InputSource::crossterm())
                }
            }
        }

        #[cfg(not(windows))]
        {
            // On Unix, crossterm already reads raw VT bytes and handles mouse.
            let _ = ssh;
            Ok(InputSource::crossterm())
        }
    }

    /// Whether `read_timeout` returns as soon as a pushed frame lands, which is
    /// what lets an idle client wait past its 16 ms poll. True only for the
    /// local console route with the frame wake working; the SSH reader and the
    /// raw VT pipe wait on their own channel and keep the short poll.
    pub fn wakes_on_frames(&self) -> bool {
        match self {
            InputSource::Crossterm { .. } => cfg!(windows) && frame_wake::available() && !pipe_mode_active(),
            #[cfg(windows)]
            InputSource::Ssh { .. } => false,
        }
    }

    /// Read one event, blocking up to `timeout`.  Returns `None` on timeout.
    #[inline]
    pub fn read_timeout(&self, timeout: Duration) -> io::Result<Option<Event>> {
        match self {
            InputSource::Crossterm { esc } => {
                let mut esc = esc.borrow_mut();
                if let Some(ev) = esc.pop() {
                    return Ok(Some(ev));
                }
                let mut left = timeout;
                loop {
                    // Never wait past the held Escape's deadline, otherwise a
                    // lone Escape would sit in the coalescer for a whole idle
                    // poll interval instead of its 50 ms window.
                    let now = Instant::now();
                    let wait = match esc.deadline_ms(now) {
                        Some(ms) => left.min(Duration::from_millis(ms)),
                        None => left,
                    };
                    let started = Instant::now();
                    // Wait on console input AND a pushed frame together, so a
                    // frame that lands mid-wait is picked up on the event
                    // rather than when this interval happens to expire.
                    //
                    // Every read on this route is a `next_queued()`, never a
                    // crossterm `poll` with a timeout: the records are read in
                    // batches and decoded by console_reader (issue #766).
                    #[cfg(windows)]
                    let wait_ms = wait.as_millis().min(u32::MAX as u128) as u32;
                    // Records already read in a batch (console_reader) do not
                    // signal the console handle: hand them out before waiting.
                    #[cfg(windows)]
                    let ready = if crate::console_reader::has_queued() { Some(next_queued()?) } else { match frame_wake::wait(wait_ms) {
                        // #658: a frame wake returns to the caller without
                        // reading console input, so it jumps over the
                        // `esc.expire()` at the foot of this loop - and that
                        // expire is the only thing that releases a lone Escape
                        // once its ESC_COALESCE_MS window is up. While frames
                        // keep arriving, which is what a busy pane does, the
                        // held Escape had no other way out. Give the deadline
                        // its chance before handing control back.
                        frame_wake::Woke::Frame => {
                            return Ok(frame_wake_release(&mut esc, Instant::now()))
                        }
                        frame_wake::Woke::Console => Some(next_queued()?),
                        frame_wake::Woke::Timeout => Some(None),
                        // No frame wake: wait on the console alone, then read
                        // one record. Only with no console handle at all does
                        // this fall back to crossterm's own wait.
                        frame_wake::Woke::Unavailable => match frame_wake::wait_console(wait_ms) {
                            Some(true) => Some(next_queued()?),
                            Some(false) => Some(None),
                            None => None,
                        },
                    } };
                    #[cfg(not(windows))]
                    let ready: Option<Option<Event>> = None;
                    let ready = match ready {
                        Some(r) => r,
                        None => {
                            if crossterm::event::poll(wait)? {
                                Some(crossterm::event::read()?)
                            } else {
                                None
                            }
                        }
                    };
                    if let Some(ev) = ready {
                        if let Some(out) = esc.feed_with(ev, Instant::now(), pull_queued) {
                            return Ok(Some(out));
                        }
                    }
                    if let Some(ev) = esc.expire(Instant::now()) {
                        return Ok(Some(ev));
                    }
                    left = left.saturating_sub(started.elapsed());
                    if left.is_zero() {
                        return Ok(None);
                    }
                }
            }
            #[cfg(windows)]
            InputSource::Ssh { rx } => match rx.recv_timeout(timeout) {
                Ok(evt) => Ok(Some(evt)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(None),
                // Reader thread gone = stdin is gone (pty closed, SSH stream
                // ended). Returning Ok(None) here would leave the client
                // spinning forever on a dead terminal (recv on a disconnected
                // channel returns immediately, so the loop also burns CPU).
                // Surface it as an error so the client detaches and exits.
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "terminal input stream closed",
                )),
            },
        }
    }

    /// Try to read one event without blocking.
    #[inline]
    pub fn try_read(&self) -> io::Result<Option<Event>> {
        match self {
            InputSource::Crossterm { esc } => {
                let mut esc = esc.borrow_mut();
                if let Some(ev) = esc.pop() {
                    return Ok(Some(ev));
                }
                loop {
                    if let Some(ev) = next_queued()? {
                        if let Some(out) = esc.feed_with(ev, Instant::now(), pull_queued) {
                            return Ok(Some(out));
                        }
                        continue;
                    }
                    return Ok(esc.expire(Instant::now()));
                }
            }
            #[cfg(windows)]
            InputSource::Ssh { rx } => match rx.try_recv() {
                Ok(evt) => Ok(Some(evt)),
                Err(_) => Ok(None),
            },
        }
    }
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

/// The look-ahead [`EscCoalesce::feed_with`] runs on: one event if the terminal
/// has already delivered it, `None` the instant it has not.
///
/// A read error is reported as "nothing queued" rather than swallowed for good:
/// the very next `poll`/`read` in the loop above hits the same broken stdin and
/// surfaces it as the `io::Error` the caller expects.
fn pull_queued() -> Option<Event> {
    next_queued().ok().flatten()
}

/// One event if the console has already delivered it, `None` the instant it
/// has not.
///
/// On Windows every queued record is read in one batch and decoded by psmux
/// (`console_reader`): the #742 tap's verdicts first, then a port of
/// crossterm 0.29's own parser. Reading one record per call cost a few calls
/// into the console host each, and where those are slow a paste took long
/// enough to drain that a key written after it was read as part of it
/// (issue #766). With no console input handle, crossterm reads as before.
#[inline]
fn next_queued() -> io::Result<Option<Event>> {
    // Every record queued is read in one batch and decoded by psmux
    // (console_reader, issue #766), the #742 tap's verdicts included. crossterm
    // reads the console only where there is no console input handle at all,
    // and then never alongside it.
    #[cfg(windows)]
    if crate::ssh_input::frame_wake::conin().is_some() {
        return Ok(crate::console_reader::next_event());
    }
    if crossterm::event::poll(Duration::ZERO)? {
        Ok(Some(crossterm::event::read()?))
    } else {
        Ok(None)
    }
}

/// Construct a press `Event::Key` with the given code and modifiers.
#[inline(always)]
fn make_key(code: KeyCode, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        state: crossterm::event::KeyEventState::empty(),
    })
}

/// Decode CSI modifier parameter (1 = none, 2 = Shift, 3 = Alt, …).
#[inline]
fn decode_modifiers(n: u16) -> KeyModifiers {
    let m = n.saturating_sub(1);
    let mut mods = KeyModifiers::empty();
    if m & 1 != 0 {
        mods |= KeyModifiers::SHIFT;
    }
    if m & 2 != 0 {
        mods |= KeyModifiers::ALT;
    }
    if m & 4 != 0 {
        mods |= KeyModifiers::CONTROL;
    }
    // Bit 8 is Meta. tmux folds it into the same modifier as Alt
    // (tty-keys.c, tty_keys_extended_key: both set KEYC_META), and psmux has no
    // separate Meta, so a terminal reporting Meta lands on Alt here too.
    if m & 8 != 0 {
        mods |= KeyModifiers::ALT;
    }
    mods
}

/// What the characters behind a `[` turned out to be.
pub(crate) enum Recovered {
    /// A complete extended key.  Everything pulled belonged to it.
    Key(Event),
    /// A complete key report that carries nothing for the client (a Kitty
    /// protocol RELEASE).  Everything pulled belonged to it and none of it is
    /// forwarded.
    Consumed,
    /// No sequence.  These are the events pulled, in arrival order; the caller
    /// owes every one of them to the client, behind the `[` itself.
    Raw(Vec<Event>),
}

/// Pull the characters sitting behind a `[` and decide whether they are an
/// extended key.
///
/// `pull` returns only what the terminal has ALREADY delivered and `None` the
/// instant it has nothing, so a `[` a person typed costs exactly one empty pull
/// and is handed straight back — no hold, no guess about typing speed.  A `[`
/// that opens a sequence the console could not parse is a different case
/// entirely: conhost flushes the whole thing in one `ReadConsoleInputW`, so
/// every remaining byte is already queued and the pulls all succeed.
///
/// Nothing pulled is ever dropped on the way out: [`Recovered::Raw`] carries
/// the events back in the order they arrived, releases included, because the
/// caller cannot re-read what this function has consumed.
pub(crate) fn recover_csi_u<F>(mut pull: F) -> Recovered
where
    F: FnMut() -> Option<Event>,
{
    let mut pulled: Vec<Event> = Vec::new();
    let mut params = String::new();
    loop {
        let Some(ev) = pull() else {
            return Recovered::Raw(pulled);
        };
        pulled.push(ev.clone());
        let Event::Key(k) = ev else {
            return Recovered::Raw(pulled);
        };
        // Releases are not sequence content.  A console that reports them
        // interleaved with the presses must not break the sequence apart.
        if k.kind == KeyEventKind::Release {
            continue;
        }
        if k.modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Recovered::Raw(pulled);
        }
        let KeyCode::Char(c) = k.code else {
            return Recovered::Raw(pulled);
        };
        match c as u32 {
            // Parameter and intermediate bytes.
            0x20..=0x3f if params.len() < CSI_MAX_PARAM_LEN => params.push(c),
            // Final byte: the sequence is complete, for better or worse.
            0x40..=0x7e => {
                return match csi_key(&params, c) {
                    CsiKey::Key(out) => Recovered::Key(out),
                    CsiKey::Absorbed => Recovered::Consumed,
                    CsiKey::NotAKey => Recovered::Raw(pulled),
                }
            }
            _ => return Recovered::Raw(pulled),
        }
    }
}

/// What a reassembled `CSI … <final>` turned out to be.
pub(crate) enum CsiKey {
    /// A key the client should see.
    Key(Event),
    /// A well formed key report that carries nothing for the client: a key
    /// RELEASE from a terminal running the Kitty protocol.  Dropping it is not
    /// a loss — psmux never asks for release reporting — and it must not be
    /// forwarded, because a release of Enter is exactly what the client's
    /// WezTerm workaround promotes back into a press.
    Absorbed,
    /// Not a key sequence; the caller hands the raw bytes back.
    NotAKey,
}

/// Decode a `CSI <code> ; <modifiers> u` key sequence — the modifyOtherKeys /
/// fixterms encoding, which xterm, Kitty, WezTerm, Windows Terminal and tmux's
/// own `extended-keys` all speak, and the only reason a terminal can report
/// Shift+Enter at all (legacy VT has no encoding for it: CR is CR whether or
/// not Shift is down).
///
/// `<code>` is the unicode code point of the unmodified key, so Shift+Enter is
/// `CSI 13;2u`.  Kitty's extra sub-parameters are tolerated: `code:shifted:base`
/// keeps only the first, and `modifiers:event` uses the event type to tell a
/// press from a release.
///
/// Every other final byte returns [`CsiKey::NotAKey`], including the ones the
/// console DOES understand (`A`-`D`, `~`, …).  Those never arrive here as loose
/// characters — conhost translates them into virtual-key records long before
/// psmux sees them — so recognising them would add a second, divergent decoder
/// for sequences that cannot reach it.
pub(crate) fn csi_key(params: &str, final_byte: char) -> CsiKey {
    if final_byte != 'u' {
        return CsiKey::NotAKey;
    }
    // `CSI ? … u`, `CSI > … u` and friends are terminal queries and replies,
    // never keys.
    if params.starts_with(['?', '<', '=', '>']) {
        return CsiKey::NotAKey;
    }
    let mut fields = params.split(';');
    let Some(code) = fields
        .next()
        .and_then(|f| f.split(':').next())
        .and_then(|f| f.parse::<u32>().ok())
    else {
        return CsiKey::NotAKey;
    };
    let mut modifier_field = fields.next().unwrap_or("1").split(':');
    let mods = match modifier_field.next() {
        // `CSI 13u` and `CSI 13;u` both mean "no modifiers".
        None | Some("") => KeyModifiers::empty(),
        Some(f) => match f.parse::<u16>() {
            Ok(n) => decode_modifiers(n),
            Err(_) => return CsiKey::NotAKey,
        },
    };
    // Kitty event types: 1 press, 2 repeat, 3 release.
    let kind = match modifier_field.next() {
        Some("3") => return CsiKey::Absorbed,
        Some("2") => KeyEventKind::Repeat,
        _ => KeyEventKind::Press,
    };
    let Some(code) = csi_u_key_code(code) else {
        return CsiKey::NotAKey;
    };
    CsiKey::Key(Event::Key(KeyEvent {
        code,
        modifiers: mods,
        kind,
        state: crossterm::event::KeyEventState::empty(),
    }))
}

/// Map the code point in a `CSI u` sequence onto the key it names.
///
/// The named keys are spelled out because `KeyCode::Char('\r')` is not the
/// Enter key to anything downstream: the client's key tables, its paste
/// heuristic and `encode_key_event` all match on `KeyCode::Enter`.
fn csi_u_key_code(code: u32) -> Option<KeyCode> {
    Some(match code {
        8 | 127 => KeyCode::Backspace,
        9 => KeyCode::Tab,
        13 => KeyCode::Enter,
        27 => KeyCode::Esc,
        c => {
            let ch = char::from_u32(c)?;
            if ch.is_control() {
                return None;
            }
            KeyCode::Char(ch)
        }
    })
}

/// Decode a UTF-16 code unit, combining surrogate pairs.
#[inline]
fn decode_utf16_unit(unit: u16, high_surrogate: &mut Option<u16>) -> Option<char> {
    if (0xD800..=0xDBFF).contains(&unit) {
        *high_surrogate = Some(unit);
        return None;
    }
    if (0xDC00..=0xDFFF).contains(&unit) {
        if let Some(hi) = high_surrogate.take() {
            let cp = 0x10000 + ((hi as u32 - 0xD800) << 10) + (unit as u32 - 0xDC00);
            return char::from_u32(cp);
        }
        return None; // orphan low surrogate
    }
    *high_surrogate = None;
    char::from_u32(unit as u32)
}

// ─── VT Input Parser ─────────────────────────────────────────────────────────
//
// Compact state machine that decodes a raw VT character stream into terminal
// events.  Handles SGR mouse, X10 mouse, CSI keyboard sequences, SS3 function
// keys, bracketed paste, Alt+key, plain characters, and control codes.

#[derive(Clone, Copy, Debug, PartialEq)]
enum PS {
    Ground,
    Escape,     // received \x1b
    CsiEntry,   // received \x1b[
    CsiParam,   // accumulating CSI parameters
    X10Mouse,   // received \x1b[M — reading 3 raw bytes
    Ss3,        // received \x1bO
    Paste,      // inside \x1b[200~ … \x1b[201~
    PasteEsc,   // received \x1b inside paste
    PasteBrk,   // received \x1b[ inside paste
    PasteNum,   // accumulating digits inside paste CSI
    /// Post-paste-flush drain: absorbs residual close-sequence characters
    /// (especially `~`) after a paste timeout flush.  Transitions to Ground
    /// on the next non-residue character or timeout tick.
    PasteDrain,
    Osc,        // inside \x1b] … waiting for ST (\x07 or \x1b\\)
    OscEsc,     // received \x1b inside OSC — might be ST
    /// Holding a `[…` that came right after a timed out Escape, until it is
    /// either an SGR mouse report's tail or plainly text (issue #1139).
    LateTail,
}

struct VtParser {
    state: PS,
    /// CSI numeric parameters (semicolon-separated).
    params: [u16; 8],
    /// Index of the *next* parameter slot (i.e. number of completed params).
    pidx: u8,
    /// Accumulator for the current (incomplete) numeric parameter.
    cur: u16,
    /// True if at least one digit has been seen for the current param.
    has_digit: bool,
    /// Private-mode indicator character (`<` for SGR mouse, `?` for DEC).
    priv_ch: u8,
    /// X10 mouse — bytes received so far (0–2).
    x10_n: u8,
    x10_buf: [u8; 3],
    /// Bracketed-paste text accumulator.
    paste: String,
    /// Timestamp when the parser entered Paste state.  Used to detect a
    /// missing close sequence (`\x1b[201~`) and force-flush after a timeout
    /// so the terminal does not hang forever (issue #197).
    paste_start: Option<std::time::Instant>,
    /// Set to `true` when the parser transitions into Paste state.
    /// The reader thread checks this flag and re-verifies VTI (Virtual
    /// Terminal Input mode) is still enabled.  ConPTY or other processes
    /// can clear VTI, which causes the close sequence (`\x1b[201~`) to be
    /// interpreted as a CSI sequence instead of passed through as raw
    /// bytes, leading to a lost close marker and terminal hang.
    needs_vti_recheck: bool,
    /// OSC sequence accumulator (e.g. for OSC 52 clipboard responses).
    osc: String,
    /// Pending high surrogate for UTF-16 decoding.
    hi_sur: Option<u16>,
    /// When the last ordinary character left this parser as text.
    ///
    /// A `0x0a` arriving within [`TEXT_BURST_MS`] of one is the LF of a pasted
    /// CRLF and not a keypress (issue #598).  This is the same clock and the
    /// same window `EscCoalesce` keeps for the `[` of an extended key (issue
    /// #654); the SSH path needs its own because `InputSource::Ssh` has no
    /// coalescer, the decode happens here in `on_ground`.
    ///
    /// A DECODED key deliberately does not refresh it, so two presses of a held
    /// key both still decode.
    last_text: Option<std::time::Instant>,
    /// When the character this parser last saw on the ground state was a CR.
    ///
    /// An LF that follows one within [`CRLF_PAIR_MS`] is the second half of a
    /// CRLF line ending and is swallowed, because the CR already produced the
    /// Enter.  Any other character clears it, so only an ADJACENT LF pairs.
    ///
    /// The window is much wider than the 20 ms text burst on purpose: the two
    /// bytes of a CRLF routinely land in different console reads when a paste
    /// arrives fragmented, which is the whole of issue #598, and 20 ms is not
    /// enough to survive that.  It is bounded at all only so that a `C-j`
    /// pressed some time after an Enter still decodes (issue #642).
    prev_cr_at: Option<std::time::Instant>,
    /// Characters held because they are the start of a `user-keys` sequence
    /// (crate::user_keys). Empty unless the option has elements.
    uk_held: String,
    /// Where the `user-keys` sequences come from: nowhere (the default, so a
    /// parser in a unit test never sees another test's table), the table the
    /// client publishes (the live input readers), or a fixed one (tests).
    uk_source: UserKeySource,
    /// When the last Escape went out because its wait ran out (issue #1139).
    /// Taken by the next ground character.
    esc_timed_out_at: Option<std::time::Instant>,
    /// The characters held in [`PS::LateTail`].
    late_tail: String,
}

enum UserKeySource {
    Off,
    Live,
    #[cfg_attr(not(test), allow(dead_code))]
    Fixed(crate::user_keys::Table),
}

impl VtParser {
    fn new() -> Self {
        Self {
            state: PS::Ground,
            params: [0; 8],
            pidx: 0,
            cur: 0,
            has_digit: false,
            priv_ch: 0,
            x10_n: 0,
            x10_buf: [0; 3],
            paste: String::new(),
            paste_start: None,
            needs_vti_recheck: false,
            osc: String::new(),
            hi_sur: None,
            last_text: None,
            prev_cr_at: None,
            uk_held: String::new(),
            uk_source: UserKeySource::Off,
            esc_timed_out_at: None,
            late_tail: String::new(),
        }
    }

    /// A parser for a live input reader: it matches the `user-keys`
    /// sequences the client publishes (crate::user_keys::set_sequences).
    fn new_live() -> Self {
        Self { uk_source: UserKeySource::Live, ..Self::new() }
    }

    /// A parser that matches a fixed `user-keys` table, for tests.
    #[cfg(test)]
    fn with_user_keys(entries: &[(u32, &str)]) -> Self {
        let table: Vec<(u32, String)> = entries.iter().map(|(n, s)| (*n, s.to_string())).collect();
        Self { uk_source: UserKeySource::Fixed(std::sync::Arc::new(table)), ..Self::new() }
    }

    /// The `user-keys` sequences to match now, if any.
    #[inline]
    fn user_key_table(&self) -> Option<crate::user_keys::Table> {
        match &self.uk_source {
            UserKeySource::Off => None,
            UserKeySource::Live => crate::user_keys::table(),
            UserKeySource::Fixed(t) => Some(t.clone()),
        }
    }

    /// True when a character left as text so recently that whatever follows is
    /// still the same run: a paste, not a key.
    #[inline]
    fn in_text_burst(&self, now: std::time::Instant) -> bool {
        self.last_text.is_some_and(|t| {
            now.saturating_duration_since(t) < std::time::Duration::from_millis(TEXT_BURST_MS)
        })
    }

    #[inline(always)]
    fn reset_csi(&mut self) {
        self.params = [0; 8];
        self.pidx = 0;
        self.cur = 0;
        self.has_digit = false;
        self.priv_ch = 0;
    }

    /// Feed one Unicode character into the parser, emitting events via `emit`.
    ///
    /// With `user-keys` set, characters that start one of its sequences are
    /// held here first (crate::user_keys): a whole sequence becomes the key
    /// UserN, and ESC and a whole sequence M-UserN. When the held text turns
    /// out to be no sequence, its first character goes through the state
    /// machine below and the rest is matched again ([`Self::release_held`]).
    /// Only from the ground state, so nothing inside a CSI, an OSC or a
    /// bracketed paste is ever a user key. What is held is bounded by the
    /// longest sequence, since a character that makes the held text no
    /// sequence's start releases it.
    #[inline]
    fn feed<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        if self.state != PS::Ground && self.uk_held.is_empty() {
            self.feed_state(ch, emit);
            return;
        }
        let Some(table) = self.user_key_table() else {
            // No sequences (any more): whatever was held goes on as text.
            for c in std::mem::take(&mut self.uk_held).chars() {
                self.feed_state(c, emit);
            }
            self.feed_state(ch, emit);
            return;
        };
        let mut again = Vec::new();
        self.match_user_keys(&table, Some(ch), &mut again, emit);
    }

    /// Match `first`, then the characters a failed match hands back in
    /// `again` (a stack, the next one on top), in a loop rather than by
    /// recursion, so a long sequence that fails late costs no stack. `again`
    /// allocates only when a match fails with characters to give back.
    fn match_user_keys<F: FnMut(Event)>(
        &mut self,
        table: &[(u32, String)],
        first: Option<char>,
        again: &mut Vec<char>,
        emit: &mut F,
    ) {
        let mut next = first;
        while let Some(c) = next.take().or_else(|| again.pop()) {
            if self.state != PS::Ground && self.uk_held.is_empty() {
                self.feed_state(c, emit);
                continue;
            }
            let mut held = std::mem::take(&mut self.uk_held);
            held.push(c);
            let (found, meta) = crate::user_keys::classify_meta_in(table, &held);
            match found {
                crate::user_keys::Match::Key(n) => {
                    if let Some(ev) = crate::user_keys::key_event_with(n, meta) {
                        emit(ev);
                    }
                }
                crate::user_keys::Match::KeyOrLonger(_) | crate::user_keys::Match::Prefix => {
                    self.uk_held = held;
                }
                crate::user_keys::Match::None => self.release_held(held, again, emit),
            }
        }
    }

    /// Held characters that are no user key (or a prefix that timed out):
    /// the first goes through the state machine, and the rest go back on
    /// `again` to be matched from the start, since a later one may begin
    /// another sequence. tmux does the same: `tty_keys_next` takes one key off
    /// the front of its buffer and looks at what is left afresh. With `abc`
    /// and `bx` set, `abx` is the text `a` and then the key of `bx`. The rest
    /// goes on top of `again`, in order, as it came before what is there.
    /// Nothing longer than the longest sequence is ever held, so the retries
    /// are bounded by it: a sequence of L characters that fails at its last
    /// one is tried again from each of its L starts, as tmux's byte at a
    /// time retry does, each step comparing the held text (at worst L cubed
    /// character compares, for sequences that are a few bytes in practice).
    fn release_held<F: FnMut(Event)>(&mut self, held: String, again: &mut Vec<char>, emit: &mut F) {
        let mut chars = held.chars();
        if let Some(first) = chars.next() {
            self.feed_state(first, emit);
        }
        let start = again.len();
        again.extend(chars);
        again[start..].reverse();
    }

    /// The VT state machine for one character.
    #[inline]
    fn feed_state<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        match self.state {
            PS::Ground   => self.on_ground(ch, emit),
            PS::Escape   => self.on_escape(ch, emit),
            PS::CsiEntry => self.on_csi_entry(ch, emit),
            PS::CsiParam => self.on_csi_param(ch, emit),
            PS::X10Mouse => self.on_x10(ch, emit),
            PS::Ss3      => self.on_ss3(ch, emit),
            PS::Paste    => self.on_paste(ch, emit),
            PS::PasteEsc => self.on_paste_esc(ch, emit),
            PS::PasteBrk => self.on_paste_brk(ch, emit),
            PS::PasteNum => self.on_paste_num(ch, emit),
            PS::PasteDrain => self.on_paste_drain(ch, emit),
            PS::Osc      => self.on_osc(ch, emit),
            PS::OscEsc   => self.on_osc_esc(ch, emit),
            PS::LateTail => self.on_late_tail(ch, emit),
        }
    }

    /// One more character of a `[…` held after a timed out Escape (issue
    /// #1139).  A whole SGR mouse tail is decoded as the report it is, by
    /// running it through the CSI states as if its Escape had waited for it;
    /// anything else is replayed as the text it was.
    fn on_late_tail<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        self.late_tail.push(ch);
        match sgr_mouse_tail_state(&self.late_tail) {
            MouseTail::Partial => {}
            MouseTail::Complete => {
                let tail = std::mem::take(&mut self.late_tail);
                self.state = PS::Escape;
                for c in tail.chars() {
                    self.feed_state(c, emit);
                }
            }
            MouseTail::Invalid => self.replay_late_tail(emit),
        }
    }

    /// Give back a held late tail as ordinary input.
    fn replay_late_tail<F: FnMut(Event)>(&mut self, emit: &mut F) {
        let tail = std::mem::take(&mut self.late_tail);
        self.state = PS::Ground;
        for c in tail.chars() {
            if self.state == PS::Ground {
                self.on_ground(c, emit);
            } else {
                self.feed_state(c, emit);
            }
        }
    }

    /// True when the parser holds a pending `\x1b` that might be a standalone
    /// Escape key or the start of a longer sequence.
    ///
    /// Held `user-keys` characters count too: they wait the same
    /// `escape-time`, as tmux waits for a partial key (tty-keys.c).
    #[inline(always)]
    fn has_pending_escape(&self) -> bool {
        self.state == PS::Escape || self.state == PS::LateTail || !self.uk_held.is_empty()
    }

    /// Emit a standalone Escape key if the timeout expired mid-sequence.
    ///
    /// Held `user-keys` characters are settled first: a whole sequence that a
    /// longer one also starts with is that key, as nothing longer arrived; any
    /// other held text gives up its first character and the rest is matched
    /// again ([`Self::release_held`]), so a sequence that starts later in it
    /// still counts (and, if it is itself unfinished, waits once more).
    fn flush_escape<F: FnMut(Event)>(&mut self, emit: &mut F) {
        if !self.uk_held.is_empty() {
            let held = std::mem::take(&mut self.uk_held);
            match self.user_key_table() {
                None => {
                    for c in held.chars() {
                        self.feed_state(c, emit);
                    }
                }
                Some(table) => match crate::user_keys::classify_meta_in(&table, &held) {
                    (crate::user_keys::Match::Key(n) | crate::user_keys::Match::KeyOrLonger(n), meta) => {
                        if let Some(ev) = crate::user_keys::key_event_with(n, meta) {
                            emit(ev);
                        }
                    }
                    (crate::user_keys::Match::Prefix | crate::user_keys::Match::None, _) => {
                        let mut again = Vec::new();
                        self.release_held(held, &mut again, emit);
                        self.match_user_keys(&table, None, &mut again, emit);
                    }
                },
            }
        }
        if self.state == PS::Escape {
            emit(make_key(KeyCode::Esc, KeyModifiers::empty()));
            self.state = PS::Ground;
            // The rest of a split mouse report may still be on its way
            // (issue #1139); `on_ground` looks at this.
            self.esc_timed_out_at = Some(std::time::Instant::now());
        }
        // A late tail that stalled is text after all.
        if self.state == PS::LateTail {
            self.replay_late_tail(emit);
        }
        // PasteDrain expires after a generous window (2 seconds) to absorb
        // any residual close-sequence characters that arrive late due to
        // SSH/ConPTY latency.  `paste_start` is reused as the drain
        // deadline timestamp.
        if self.state == PS::PasteDrain {
            let expired = match self.paste_start {
                Some(start) => start.elapsed().as_millis() >= 2000,
                None => true,
            };
            if expired {
                self.state = PS::Ground;
                self.paste_start = None;
            }
        }
    }

    /// Cancel a pending escape without emitting it.  Used when ConPTY has
    /// already consumed the ESC as part of a recognised VT sequence and
    /// delivered a VK event instead — the ESC in the parser is stale.
    fn cancel_escape(&mut self) {
        if self.state == PS::Escape {
            self.state = PS::Ground;
        }
        // A held lone ESC is the same stale ESC.
        if self.uk_held == "\x1b" {
            self.uk_held.clear();
        }
    }

    /// True when the parser is inside a bracketed-paste sequence.
    #[inline(always)]
    fn is_in_paste(&self) -> bool {
        matches!(self.state, PS::Paste | PS::PasteEsc | PS::PasteBrk | PS::PasteNum)
    }

    /// Maximum paste buffer size (1 MB).  Prevents unbounded memory growth
    /// if the close sequence is never received.
    const PASTE_MAX_BYTES: usize = 1_048_576;

    /// Maximum time (in seconds) to stay in Paste state before force-flushing.
    /// If the `\x1b[201~` terminator is lost (e.g. ConPTY strips it, or sshd
    /// transforms it), this prevents the parser from being stuck forever,
    /// which would make the terminal completely unresponsive (issue #197).
    const PASTE_TIMEOUT_SECS: u64 = 2;

    /// Force-flush a stale paste if we have been in Paste state for too long
    /// or the buffer has exceeded the size limit.  Called on every timeout
    /// tick from the reader thread.
    fn flush_stale_paste<F: FnMut(Event)>(&mut self, emit: &mut F) {
        if !self.is_in_paste() { return; }

        let should_flush = if let Some(start) = self.paste_start {
            start.elapsed().as_secs() >= Self::PASTE_TIMEOUT_SECS
                || self.paste.len() >= Self::PASTE_MAX_BYTES
        } else {
            false
        };

        if should_flush {
            ssh_debug_log(&format!(
                "flush_stale_paste: forcing flush after {}ms, {} chars (state={:?})",
                self.paste_start.map(|s| s.elapsed().as_millis()).unwrap_or(0),
                self.paste.len(),
                self.state,
            ));
            // Save current state before flushing to determine the correct
            // transition for absorbing residual close-sequence characters.
            let pre_flush_state = self.state;
            let text = std::mem::take(&mut self.paste);
            if !text.is_empty() {
                emit(Event::Paste(text));
            }
            self.paste_start = None;
            // Transition to the appropriate state to absorb any remaining
            // characters of the close sequence (\x1b[201~) that may still
            // be in-flight.  Going directly to Ground would cause residual
            // characters (especially the trailing '~') to leak as visible
            // input (issue #197).
            match pre_flush_state {
                PS::Paste => {
                    // Close sequence hasn't started arriving through the
                    // VT parser.  However, ConPTY may have stripped the
                    // CSI prefix (\x1b[201) and only leaked the final `~`.
                    // Transition to PasteDrain to absorb that residue.
                    // Reuse paste_start as the drain deadline (500 ms window).
                    self.cur = 0;
                    self.paste_start = Some(std::time::Instant::now());
                    self.state = PS::PasteDrain;
                    ssh_debug_log(&format!(
                        "flush_stale_paste: transitioning to PasteDrain (pre={:?} post={:?})",
                        pre_flush_state, self.state,
                    ));
                }
                PS::PasteEsc => {
                    // Already consumed \x1b.  Transition to Escape so the
                    // remaining [201~ is processed as a normal CSI (which
                    // dispatch_tilde discards for param 201).
                    self.cur = 0;
                    self.state = PS::Escape;
                }
                PS::PasteBrk => {
                    // Consumed \x1b[.  Transition to CsiEntry.
                    self.reset_csi();
                    self.state = PS::CsiEntry;
                }
                PS::PasteNum => {
                    // Consumed \x1b[ plus digits (cur holds accumulated
                    // value).  Transition to CsiParam so the final ~
                    // dispatches via dispatch_tilde (which ignores 201).
                    let saved_cur = self.cur;
                    self.reset_csi();
                    self.cur = saved_cur;
                    self.has_digit = true;
                    self.state = PS::CsiParam;
                }
                _ => {
                    self.cur = 0;
                    self.state = PS::Ground;
                }
            }
        }
    }

    // ── Ground ───────────────────────────────────────────────────────────

    #[inline]
    fn on_ground<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        let now = std::time::Instant::now();
        // Issue #1139: a `[` soon after an Escape that timed out may be the
        // rest of an SGR mouse report a network pause split after its ESC.
        // Hold it (and what follows) until that is settled.  Only the very
        // next character counts, so `esc_timed_out_at` is taken either way.
        let after_timed_out_esc = self.esc_timed_out_at.take().is_some_and(|t| {
            now.saturating_duration_since(t) < std::time::Duration::from_millis(LATE_MOUSE_TAIL_MS)
        });
        if ch == '[' && after_timed_out_esc {
            self.late_tail.clear();
            self.late_tail.push('[');
            self.state = PS::LateTail;
            return;
        }
        // A 0x0a that lands inside a run of text is the LF of a pasted CRLF,
        // not a keypress (issue #598).
        //
        // Ctrl+J IS the byte 0x0a, so the arm below decodes a bare one as C-j
        // and that is right for a key somebody pressed (issue #642).  Inside a
        // paste it is payload, and the difference is not cosmetic: a decoded
        // key ENDS the client's text run, so it flushes what it has as one
        // `send-paste`, sends C-j on its own, then opens a FRESH paste for the
        // next line.  A three line clipboard reaches the pane as three
        // separately bracketed pastes with a literal LF between them, and a
        // shell with bracketed paste on runs each one as its own command line.
        //
        // This is the rule #654 already applies to the `[` of an extended key,
        // on the same 20 ms window and for the same reason: a decoder must not
        // eat the user's own clipboard.  A real C-j opens its burst, so it is
        // not in a text run and still decodes, which is all #642 asked for.
        //
        // Two things tell a paste's LF from a keypress, and the CRLF pairing is
        // the one that carries the reproduction: it needs no clock, so it holds
        // however badly the two bytes are split across reads.  The 20 ms window
        // is the fallback for a paste that carries BARE LFs, the shape a Unix
        // file gives a Mac clipboard.
        let was_cr = std::mem::take(&mut self.prev_cr_at).is_some_and(|t| {
            now.saturating_duration_since(t) < std::time::Duration::from_millis(CRLF_PAIR_MS)
        });
        if ch == '\n' && (was_cr || self.in_text_burst(now)) {
            if !was_cr {
                // A bare LF stands in for the whole line ending.
                self.last_text = Some(now);
                emit(make_key(KeyCode::Enter, KeyModifiers::empty()));
            }
            // After a CR the Enter has already gone out, so the LF is the rest
            // of ONE line ending and is swallowed.  The run stays alive either
            // way so the next line's bytes are still inside it.
            self.last_text = Some(now);
            return;
        }
        match ch {
            '\x1b' => {
                self.state = PS::Escape;
            }
            '\r' => {
                self.prev_cr_at = Some(now);
                emit(make_key(KeyCode::Enter, KeyModifiers::empty()))
            }
            // NOTE: 0x0a deliberately has NO arm here.  It falls through to the
            // Ctrl+A..Ctrl+Z arm below, which turns it into C-j (issue #642).
            //
            // Ctrl+<letter> puts the letter's low five bits on the wire, so
            // Ctrl+J IS the byte LF, the way Ctrl+I is Tab and Ctrl+M is CR.
            // Those two collisions have a named key on the other side and tmux
            // treats each pair as one key, which is why `'\t'` and `'\r'` keep
            // their arms.  0x0a has no such name: Enter is 0x0d, so the only
            // key 0x0a can be is C-j, and that is what tmux calls it (measured
            // against tmux 3.6a: `bind -n C-j` fires on the byte, and a `C-j`
            // prefix arms).  Sharing an arm with `'\r'` reported it as an
            // unmodified Enter, so a `C-j` prefix was dead on every client
            // where needs_vt_input() is true — WezTerm, the JetBrains
            // terminals, and everything over SSH — while it worked under
            // Windows Terminal, whose records take the native path.
            '\t' => emit(make_key(KeyCode::Tab, KeyModifiers::empty())),
            '\x7f' => emit(make_key(KeyCode::Backspace, KeyModifiers::empty())),
            // NOTE: 0x08 deliberately has NO arm here.  It falls through to the
            // Ctrl+A..Ctrl+Z arm below, which turns it into C-h, matching tmux
            // exactly: writing a raw 0x08 into a real tmux client pty fires
            // `bind-key -n C-h` and not `bind-key -n C-BSpace` (measured against
            // tmux 3.4).  A special case used to sit here mapping 0x08 to an
            // UNMODIFIED Backspace, which dropped the modifier on this path the
            // same way the console path did before #610: over SSH, WezTerm and
            // JetBrains terminals (every client where needs_vt_input() is true)
            // both Ctrl+Backspace and Ctrl+H reached the pane as 0x7f instead of
            // 0x08, so PSReadLine deleted one character instead of killing a
            // word and no `bind-key C-h` could ever match.  Plain Backspace is
            // unaffected: terminals send 0x7f for it, handled by the arm above.
            '\0' => emit(make_key(KeyCode::Char(' '), KeyModifiers::CONTROL)),
            c if c as u32 >= 1 && (c as u32) <= 26 => {
                // Ctrl+A … Ctrl+Z
                let letter = (b'a' + (c as u8) - 1) as char;
                emit(make_key(KeyCode::Char(letter), KeyModifiers::CONTROL));
            }
            c if c as u32 == 28 => emit(make_key(KeyCode::Char('\\'), KeyModifiers::CONTROL)),
            c if c as u32 == 29 => emit(make_key(KeyCode::Char(']'), KeyModifiers::CONTROL)),
            c if c as u32 == 30 => emit(make_key(KeyCode::Char('^'), KeyModifiers::CONTROL)),
            c if c as u32 == 31 => emit(make_key(KeyCode::Char('_'), KeyModifiers::CONTROL)),
            c => {
                // Ordinary text keeps the run alive.  Only this arm does: a
                // decoded key must not, or a held key would stop decoding.
                self.last_text = Some(now);
                emit(make_key(KeyCode::Char(c), KeyModifiers::empty()))
            }
        }
    }

    // ── Escape ───────────────────────────────────────────────────────────

    fn on_escape<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        match ch {
            '[' => {
                self.reset_csi();
                self.state = PS::CsiEntry;
            }
            'O' => {
                self.state = PS::Ss3;
            }
            '\x1b' => {
                // Double-Esc → emit one Escape, stay in Escape state.
                emit(make_key(KeyCode::Esc, KeyModifiers::empty()));
            }
            ']' => {
                // OSC sequence start (\x1b])
                self.osc.clear();
                self.state = PS::Osc;
            }
            '\r' | '\n' => {
                // ESC+CR / ESC+LF → Alt+Enter, emitted as a single event.
                // Windows Terminal sends ESC+CR for Shift+Enter; forwarding one
                // \x1b\r (re-emitted by encode_key_event) lets TUI apps such as
                // the Copilot and Claude CLIs insert a newline instead of
                // submitting the prompt (issue #396).
                //
                // ESC+LF stays paired with ESC+CR here even though a BARE 0x0a
                // is now C-j (see `on_ground`).  The asymmetry is deliberate:
                // measured end to end, `\x1b\n` reaches a pane as `\x1b\r`
                // today and would reach it as `0a` if this were decoded as
                // M-C-j, because a named `C-M-<letter>` does not go through
                // `encode_key_event` at all — `write_named_key_to_pane` injects
                // a console record first and ConPTY drops the Alt from it.
                // Neither is the `\x1b\n` the terminal sent, so making this
                // right is a separate problem in the OUTPUT path and does not
                // belong to #642.
                emit(make_key(KeyCode::Enter, KeyModifiers::ALT));
                self.state = PS::Ground;
            }
            c if c >= ' ' && c <= '~' => {
                // Alt + printable character.
                emit(make_key(KeyCode::Char(c), KeyModifiers::ALT));
                self.state = PS::Ground;
            }
            c => {
                // Unknown after Esc — emit Esc then re-process char.
                emit(make_key(KeyCode::Esc, KeyModifiers::empty()));
                self.state = PS::Ground;
                self.on_ground(c, emit);
            }
        }
    }

    // ── CSI entry (\x1b[ received) ───────────────────────────────────────

    fn on_csi_entry<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        match ch {
            '<' => {
                self.priv_ch = b'<';
                self.state = PS::CsiParam;
            }
            '?' => {
                self.priv_ch = b'?';
                self.state = PS::CsiParam;
            }
            '0'..='9' => {
                self.cur = (ch as u16) - (b'0' as u16);
                self.has_digit = true;
                self.state = PS::CsiParam;
            }
            ';' => {
                // Empty first param (implicitly 0).
                self.finish_param();
                self.state = PS::CsiParam;
            }
            'M' => {
                // X10 mouse: \x1b[M followed by 3 raw bytes.
                self.x10_n = 0;
                self.state = PS::X10Mouse;
            }
            // CSI with immediate final character (no params).
            c @ ('A'..='Z' | 'a'..='z' | '~') => {
                self.finish_param();
                self.dispatch_csi(c, emit);
                // dispatch_csi sets state (Ground or Paste).
            }
            '\x1b' => {
                // Abort — new escape sequence starting.
                self.state = PS::Escape;
            }
            _ => {
                // Unknown — discard and return to ground.
                self.state = PS::Ground;
            }
        }
    }

    // ── CSI parameter accumulation ───────────────────────────────────────

    fn on_csi_param<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        match ch {
            '0'..='9' => {
                self.cur = self.cur.saturating_mul(10).saturating_add((ch as u16) - (b'0' as u16));
                self.has_digit = true;
            }
            ';' => {
                self.finish_param();
            }
            ':' => {
                // Sub-parameter separator (kitty protocol, etc.) — accumulate
                // like ';' for simplicity; sufficient for SGR mouse.
                self.finish_param();
            }
            c @ ('A'..='Z' | 'a'..='z' | '~') => {
                self.finish_param();
                self.dispatch_csi(c, emit);
                // dispatch_csi sets state (Ground or Paste).
            }
            '\x1b' => {
                self.state = PS::Escape;
            }
            _ => {
                // Unexpected intermediate byte — discard whole sequence.
                self.state = PS::Ground;
            }
        }
    }

    /// Push the current accumulator into the param array and reset.
    #[inline]
    fn finish_param(&mut self) {
        if (self.pidx as usize) < self.params.len() {
            self.params[self.pidx as usize] = self.cur;
            self.pidx += 1;
        }
        self.cur = 0;
        self.has_digit = false;
    }

    // ── CSI dispatch ─────────────────────────────────────────────────────

    /// Dispatch a complete CSI sequence.  Sets `self.state` to Ground (or
    /// Paste for `\x1b[200~`).
    fn dispatch_csi<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        // SGR mouse: \x1b[<Pb;Px;PyM/m
        if self.priv_ch == b'<' {
            self.dispatch_sgr_mouse(ch, emit);
            self.state = PS::Ground;
            return;
        }

        // DEC private-mode sequences (\x1b[?…) — ignore silently.
        if self.priv_ch == b'?' {
            self.state = PS::Ground;
            return;
        }

        // Bracketed paste start: \x1b[200~
        if ch == '~' && self.pidx >= 1 && self.params[0] == 200 {
            self.paste.clear();
            self.paste_start = Some(std::time::Instant::now());
            self.needs_vti_recheck = true;
            self.state = PS::Paste;
            return;
        }

        // Modifier — second param when present (e.g. \x1b[1;5A = Ctrl+Up).
        let mods = if self.pidx >= 2 {
            decode_modifiers(self.params[1])
        } else {
            KeyModifiers::empty()
        };

        match ch {
            'A' => emit(make_key(KeyCode::Up, mods)),
            'B' => emit(make_key(KeyCode::Down, mods)),
            'C' => emit(make_key(KeyCode::Right, mods)),
            'D' => emit(make_key(KeyCode::Left, mods)),
            'H' => emit(make_key(KeyCode::Home, mods)),
            'F' => emit(make_key(KeyCode::End, mods)),
            'P' => emit(make_key(KeyCode::F(1), mods)),
            'Q' => emit(make_key(KeyCode::F(2), mods)),
            'R' => emit(make_key(KeyCode::F(3), mods)),
            'S' => emit(make_key(KeyCode::F(4), mods)),
            'Z' => emit(make_key(KeyCode::BackTab, KeyModifiers::SHIFT)),
            'I' if self.pidx <= 1 && self.params[0] == 0 => emit(Event::FocusGained),
            'O' if self.pidx <= 1 && self.params[0] == 0 => emit(Event::FocusLost),
            // XTWINOPS text-area size report `\x1b[8;rows;cols t` — the reply
            // to our `\x1b[18t` query. This is how the client learns (and
            // tracks) the terminal size when attached over a Cygwin/MSYS pty
            // (mintty, issue #474), where no console resize events exist.
            't' if self.pidx >= 3 && self.params[0] == 8 => {
                let rows = self.params[1];
                let cols = self.params[2];
                if rows > 0 && cols > 0 {
                    emit(Event::Resize(cols, rows));
                }
            }
            // `CSI <code> ; <modifiers> u` — the modifyOtherKeys / fixterms
            // extended key.  This parser reads real bytes, so unlike the
            // console path it has the whole sequence in hand; without an arm
            // here it fell through to the discard below and the key vanished
            // outright, which is how a terminal-side Shift+Enter binding
            // silently did nothing over SSH.  See [`csi_u_key_code`] for why
            // the code point becomes a named `KeyCode`.
            'u' => {
                // A Kitty protocol RELEASE report (`CSI 13;2:3u`, the event
                // type riding behind the modifiers on a sub-parameter) carries
                // nothing for the client, and this parser keeps sub-parameters
                // as ordinary ones, so without this the console path absorbed
                // the release while the VT path turned it into a second press.
                // psmux never asks a terminal for release reporting; when one
                // sends it anyway, both paths now drop it.
                let kitty_release = self.pidx >= 3 && self.params[2] == 3;
                if !kitty_release {
                    if let Some(code) = csi_u_key_code(self.params[0] as u32) {
                        emit(make_key(code, mods));
                    }
                }
            }
            '~' => self.dispatch_tilde(mods, emit),
            _ => {} // Unknown — silently discard.
        }
        self.state = PS::Ground;
    }

    /// Dispatch CSI `~` (tilde) sequences: `\x1b[N~` or `\x1b[N;mod~`.
    fn dispatch_tilde<F: FnMut(Event)>(&self, mods: KeyModifiers, emit: &mut F) {
        let n = self.params[0];
        let code = match n {
            1 | 7 => KeyCode::Home,
            2 => KeyCode::Insert,
            3 => KeyCode::Delete,
            4 | 8 => KeyCode::End,
            5 => KeyCode::PageUp,
            6 => KeyCode::PageDown,
            11 => KeyCode::F(1),
            12 => KeyCode::F(2),
            13 => KeyCode::F(3),
            14 => KeyCode::F(4),
            15 => KeyCode::F(5),
            17 => KeyCode::F(6),
            18 => KeyCode::F(7),
            19 => KeyCode::F(8),
            20 => KeyCode::F(9),
            21 => KeyCode::F(10),
            23 => KeyCode::F(11),
            24 => KeyCode::F(12),
            _ => return,
        };
        emit(make_key(code, mods));
    }

    // ── SGR mouse ────────────────────────────────────────────────────────

    /// Decode SGR mouse: `\x1b[<Pb;Px;PyM` (press/drag) or `…m` (release).
    fn dispatch_sgr_mouse<F: FnMut(Event)>(&self, final_ch: char, emit: &mut F) {
        if self.pidx < 3 {
            return;
        }
        let pb = self.params[0];
        let px = self.params[1].saturating_sub(1); // → 0-based column
        let py = self.params[2].saturating_sub(1); // → 0-based row
        let is_release = final_ch == 'm';

        let btn_id    = pb & 0x03;
        let is_shift  = pb & 0x04 != 0;
        let is_alt    = pb & 0x08 != 0;
        let is_ctrl   = pb & 0x10 != 0;
        let is_motion = pb & 0x20 != 0;
        let is_scroll = pb & 0x40 != 0;

        let mut modifiers = KeyModifiers::empty();
        if is_shift { modifiers |= KeyModifiers::SHIFT; }
        if is_alt   { modifiers |= KeyModifiers::ALT; }
        if is_ctrl  { modifiers |= KeyModifiers::CONTROL; }

        // Wheel buttons 64..67 are up, down, left, right. A trackpad sends
        // left/right for the sideways drift of a vertical swipe, so reading
        // them as down makes an upward scroll jitter.
        let kind = if is_scroll {
            match btn_id {
                0 => MouseEventKind::ScrollUp,
                1 => MouseEventKind::ScrollDown,
                2 => MouseEventKind::ScrollLeft,
                _ => MouseEventKind::ScrollRight,
            }
        } else if is_release {
            let button = match btn_id {
                0 => MouseButton::Left,
                1 => MouseButton::Middle,
                2 => MouseButton::Right,
                _ => MouseButton::Left,
            };
            MouseEventKind::Up(button)
        } else if is_motion {
            if btn_id == 3 {
                MouseEventKind::Moved
            } else {
                let button = match btn_id {
                    0 => MouseButton::Left,
                    1 => MouseButton::Middle,
                    2 => MouseButton::Right,
                    _ => MouseButton::Left,
                };
                MouseEventKind::Drag(button)
            }
        } else {
            let button = match btn_id {
                0 => MouseButton::Left,
                1 => MouseButton::Middle,
                2 => MouseButton::Right,
                _ => MouseButton::Left,
            };
            MouseEventKind::Down(button)
        };

        emit(Event::Mouse(MouseEvent {
            kind,
            column: px,
            row: py,
            modifiers,
        }));
    }

    // ── X10 mouse ────────────────────────────────────────────────────────

    fn on_x10<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        let byte = (ch as u32).min(255) as u8;
        self.x10_buf[self.x10_n as usize] = byte;
        self.x10_n += 1;
        if self.x10_n < 3 {
            return;
        }
        // Got all 3 bytes: button, column+33, row+33.
        self.state = PS::Ground;
        let raw_btn = self.x10_buf[0].wrapping_sub(32);
        let col = self.x10_buf[1].wrapping_sub(33) as u16;
        let row = self.x10_buf[2].wrapping_sub(33) as u16;

        let btn_id    = raw_btn & 0x03;
        let is_motion = raw_btn & 0x20 != 0;
        let is_scroll = raw_btn & 0x40 != 0;

        let mut modifiers = KeyModifiers::empty();
        if raw_btn & 0x04 != 0 { modifiers |= KeyModifiers::SHIFT; }
        if raw_btn & 0x08 != 0 { modifiers |= KeyModifiers::ALT; }
        if raw_btn & 0x10 != 0 { modifiers |= KeyModifiers::CONTROL; }

        let kind = if is_scroll {
            match btn_id {
                0 => MouseEventKind::ScrollUp,
                1 => MouseEventKind::ScrollDown,
                2 => MouseEventKind::ScrollLeft,
                _ => MouseEventKind::ScrollRight,
            }
        } else if is_motion {
            match btn_id {
                0 => MouseEventKind::Drag(MouseButton::Left),
                1 => MouseEventKind::Drag(MouseButton::Middle),
                2 => MouseEventKind::Drag(MouseButton::Right),
                _ => MouseEventKind::Moved,
            }
        } else if btn_id == 3 {
            // X10 "release" encoding.
            MouseEventKind::Up(MouseButton::Left)
        } else {
            let button = match btn_id {
                0 => MouseButton::Left,
                1 => MouseButton::Middle,
                2 => MouseButton::Right,
                _ => MouseButton::Left,
            };
            MouseEventKind::Down(button)
        };

        emit(Event::Mouse(MouseEvent { kind, column: col, row: row, modifiers }));
    }

    // ── SS3 (\x1bO) ─────────────────────────────────────────────────────

    fn on_ss3<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        self.state = PS::Ground;
        match ch {
            'A' => emit(make_key(KeyCode::Up, KeyModifiers::empty())),
            'B' => emit(make_key(KeyCode::Down, KeyModifiers::empty())),
            'C' => emit(make_key(KeyCode::Right, KeyModifiers::empty())),
            'D' => emit(make_key(KeyCode::Left, KeyModifiers::empty())),
            'H' => emit(make_key(KeyCode::Home, KeyModifiers::empty())),
            'F' => emit(make_key(KeyCode::End, KeyModifiers::empty())),
            'P' => emit(make_key(KeyCode::F(1), KeyModifiers::empty())),
            'Q' => emit(make_key(KeyCode::F(2), KeyModifiers::empty())),
            'R' => emit(make_key(KeyCode::F(3), KeyModifiers::empty())),
            'S' => emit(make_key(KeyCode::F(4), KeyModifiers::empty())),
            _ => {
                // Unknown SS3 — emit Alt+char as fallback.
                emit(make_key(KeyCode::Char(ch), KeyModifiers::ALT));
            }
        }
    }

    // ── Bracketed paste (\x1b[200~ … \x1b[201~) ─────────────────────────

    fn on_paste<F: FnMut(Event)>(&mut self, ch: char, _emit: &mut F) {
        if ch == '\x1b' {
            self.state = PS::PasteEsc;
        } else if self.paste.len() < Self::PASTE_MAX_BYTES {
            self.paste.push(ch);
        }
    }

    fn on_paste_esc<F: FnMut(Event)>(&mut self, ch: char, _emit: &mut F) {
        if ch == '[' {
            self.state = PS::PasteBrk;
        } else {
            self.paste.push('\x1b');
            self.paste.push(ch);
            self.state = PS::Paste;
        }
    }

    fn on_paste_brk<F: FnMut(Event)>(&mut self, ch: char, _emit: &mut F) {
        if ch.is_ascii_digit() {
            self.cur = (ch as u16) - (b'0' as u16);
            self.state = PS::PasteNum;
        } else {
            self.paste.push('\x1b');
            self.paste.push('[');
            self.paste.push(ch);
            self.state = PS::Paste;
        }
    }

    fn on_paste_num<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        if ch.is_ascii_digit() {
            self.cur = self.cur.saturating_mul(10).saturating_add((ch as u16) - (b'0' as u16));
        } else if ch == '~' && self.cur == 201 {
            // \x1b[201~ — paste end.
            let text = std::mem::take(&mut self.paste);
            self.paste_start = None;
            emit(Event::Paste(text));
            self.state = PS::Ground;
        } else {
            // Not the end marker — push partial escape into paste buffer.
            self.paste.push('\x1b');
            self.paste.push('[');
            let s = self.cur.to_string();
            self.paste.push_str(&s);
            self.paste.push(ch);
            self.cur = 0;
            self.state = PS::Paste;
        }
    }

    /// Post-paste-flush drain: absorbs residual close-sequence characters
    /// (`~`, `[`, digits, ESC) that may arrive after a paste timeout flush.
    /// ConPTY can strip the CSI prefix of `\x1b[201~` and leak only the
    /// final `~`, which would otherwise appear as a visible character.
    fn on_paste_drain<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        match ch {
            '~' | '[' | '0'..='9' => {
                // Likely residue from a stripped close sequence — absorb.
                ssh_debug_log(&format!("PasteDrain: absorbing residue char {:?}", ch));
            }
            '\x1b' => {
                // ESC could start a new close sequence that ConPTY partially
                // passed through.  Transition to Escape to let the CSI
                // parser handle it (dispatch_tilde ignores param 201).
                self.paste_start = None;
                self.state = PS::Escape;
            }
            _ => {
                // Non-residue character: drain is done, process normally.
                self.paste_start = None;
                self.state = PS::Ground;
                self.on_ground(ch, emit);
            }
        }
    }

    // ── OSC (Operating System Command) ───────────────────────────────────
    //
    // Accumulates \x1b] ... ST where ST is \x07 (BEL) or \x1b\\.
    // Used to parse OSC 52 clipboard responses from the client terminal.

    fn on_osc<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        match ch {
            '\x07' => {
                // ST (BEL) — dispatch OSC
                self.dispatch_osc(emit);
                self.state = PS::Ground;
            }
            '\x1b' => {
                // Possible start of ST (\x1b\\)
                self.state = PS::OscEsc;
            }
            c => {
                // Safety limit: 128 KB
                if self.osc.len() < 131072 {
                    self.osc.push(c);
                }
            }
        }
    }

    fn on_osc_esc<F: FnMut(Event)>(&mut self, ch: char, emit: &mut F) {
        if ch == '\\' {
            // ST (\x1b\\) — dispatch OSC
            self.dispatch_osc(emit);
            self.state = PS::Ground;
        } else {
            // Not ST — abort OSC, re-process as new escape sequence
            self.osc.clear();
            self.state = PS::Escape;
            self.on_escape(ch, emit);
        }
    }

    fn dispatch_osc<F: FnMut(Event)>(&self, emit: &mut F) {
        // OSC 52 clipboard response: "52;<selection>;<base64data>"
        if let Some(rest) = self.osc.strip_prefix("52;") {
            if let Some(sc_idx) = rest.find(';') {
                let data = &rest[sc_idx + 1..];
                // Ignore queries ("?") and empty responses
                if data != "?" && !data.is_empty() {
                    if let Some(text) = crate::util::base64_decode(data) {
                        if !text.is_empty() {
                            emit(Event::Paste(text));
                        }
                    }
                }
            }
        }
        // All other OSC sequences silently discarded
    }
}

// ─── VK-code → KeyCode mapping (Windows Console API) ─────────────────────────

/// Map a Windows virtual-key code to a crossterm `KeyCode`.
/// Returns `None` for modifier-only keys (Ctrl, Shift, Alt, CapsLock, etc.)
/// and other keys we don't need to handle.
#[cfg(windows)]
fn vk_to_keycode(vk: u16) -> Option<KeyCode> {
    match vk {
        0x08 => Some(KeyCode::Backspace),   // VK_BACK
        0x09 => Some(KeyCode::Tab),         // VK_TAB
        0x0D => Some(KeyCode::Enter),       // VK_RETURN
        0x1B => Some(KeyCode::Esc),         // VK_ESCAPE
        0x20 => Some(KeyCode::Char(' ')),   // VK_SPACE
        0x21 => Some(KeyCode::PageUp),      // VK_PRIOR
        0x22 => Some(KeyCode::PageDown),    // VK_NEXT
        0x23 => Some(KeyCode::End),         // VK_END
        0x24 => Some(KeyCode::Home),        // VK_HOME
        0x25 => Some(KeyCode::Left),        // VK_LEFT
        0x26 => Some(KeyCode::Up),          // VK_UP
        0x27 => Some(KeyCode::Right),       // VK_RIGHT
        0x28 => Some(KeyCode::Down),        // VK_DOWN
        0x2D => Some(KeyCode::Insert),      // VK_INSERT
        0x2E => Some(KeyCode::Delete),      // VK_DELETE
        0x70 => Some(KeyCode::F(1)),        // VK_F1
        0x71 => Some(KeyCode::F(2)),
        0x72 => Some(KeyCode::F(3)),
        0x73 => Some(KeyCode::F(4)),
        0x74 => Some(KeyCode::F(5)),
        0x75 => Some(KeyCode::F(6)),
        0x76 => Some(KeyCode::F(7)),
        0x77 => Some(KeyCode::F(8)),
        0x78 => Some(KeyCode::F(9)),
        0x79 => Some(KeyCode::F(10)),
        0x7A => Some(KeyCode::F(11)),
        0x7B => Some(KeyCode::F(12)),       // VK_F12
        _ => None,
    }
}

/// Fold ConPTY's VT-input NUL record onto `C-Space` (issue #508).
///
/// With `ENABLE_VIRTUAL_TERMINAL_INPUT` set, conhost re-encodes every
/// NUL-producing chord — Ctrl+Space, Ctrl+@, Ctrl+2, Ctrl+Shift+2, or a
/// literal 0x00 byte written by a win32-input-mode terminal such as WezTerm —
/// as the single KEY_EVENT
///
/// ```text
/// vk=VK_2 (0x32)  u_char=0  ctrl=CTRL|SHIFT
/// ```
///
/// the same encoding issue #504 measured on the native input path.  The
/// `u_char == 0` branch of the reader cannot hand this to the VT parser
/// (there is no character to feed), and `vk_to_keycode` has no `VK_2` entry,
/// so the key evaporated and a `C-Space` prefix was dead under WezTerm.
///
/// Mirror tmux (`tty-keys.c`: "C-Space is special"), the Ground-state `'\0'`
/// arm of the VT parser, and `fold_nul_to_ctrl_space` on the native path:
/// emit `Char(' ')` with CONTROL, SHIFT stripped, ALT preserved.  ALT-bearing
/// records are excluded, matching the native fold's AltGr guard.
#[cfg(windows)]
fn vk_nul_to_ctrl_space(vk: u16, mods: KeyModifiers) -> Option<(KeyCode, KeyModifiers)> {
    if vk == 0x32
        && mods.contains(KeyModifiers::CONTROL)
        && !mods.contains(KeyModifiers::ALT)
    {
        Some((
            KeyCode::Char(' '),
            mods.difference(KeyModifiers::SHIFT) | KeyModifiers::CONTROL,
        ))
    } else {
        None
    }
}

/// Extract crossterm `KeyModifiers` from Win32 `dwControlKeyState`.
#[cfg(windows)]
fn vk_modifiers(state: u32) -> KeyModifiers {
    let mut m = KeyModifiers::empty();
    if state & 0x0010 != 0 { m |= KeyModifiers::SHIFT; }      // SHIFT_PRESSED
    if state & (0x0001 | 0x0002) != 0 { m |= KeyModifiers::ALT; }     // LEFT/RIGHT_ALT
    if state & (0x0004 | 0x0008) != 0 { m |= KeyModifiers::CONTROL; } // LEFT/RIGHT_CTRL
    m
}

// ─── Debug logging ───────────────────────────────────────────────────────────

/// Global log file shared across all threads (main + reader).
#[cfg(windows)]
static SSH_LOG: std::sync::LazyLock<std::sync::Mutex<Option<std::fs::File>>> =
    std::sync::LazyLock::new(|| {
        let dir = crate::paths::psmux_dir();
        let _ = std::fs::create_dir_all(&dir);
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(format!("{}/ssh_input.log", dir))
            .ok();
        std::sync::Mutex::new(f)
    });

/// Write a line to `~/.psmux/ssh_input.log`.  Always active in SSH mode;
/// set `PSMUX_SSH_DEBUG=1` for verbose per-event logging.
#[cfg(windows)]
fn ssh_debug_log(msg: &str) {
    use std::io::Write;
    if let Ok(mut guard) = SSH_LOG.lock() {
        if let Some(f) = guard.as_mut() {
            let _ = writeln!(f, "{}", msg);
            let _ = f.flush();
        }
    }
}

/// No-op on non-Windows: the SSH reader thread and its log file are
/// Windows-only (`SSH_LOG` above is not built there).
#[cfg(not(windows))]
fn ssh_debug_log(_msg: &str) {}

/// True when verbose per-event logging is enabled.
#[cfg(windows)]
fn ssh_verbose() -> bool {
    std::env::var("PSMUX_SSH_DEBUG").ok().as_deref() == Some("1")
}

// ─── Windows: SSH reader thread + Win32 FFI ──────────────────────────────────

#[cfg(windows)]
fn start_ssh_reader() -> io::Result<std::sync::mpsc::Receiver<Event>> {
    use std::ffi::c_void;
    use std::sync::mpsc;

    // ── Win32 constants ──────────────────────────────────────────────────
    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;
    const ENABLE_WINDOW_INPUT: u32          = 0x0008;
    const ENABLE_MOUSE_INPUT: u32           = 0x0010;
    const ENABLE_EXTENDED_FLAGS: u32        = 0x0080;
    const ENABLE_LINE_INPUT: u32            = 0x0002;
    const ENABLE_ECHO_INPUT: u32            = 0x0004;
    const ENABLE_PROCESSED_INPUT: u32       = 0x0001;
    const ENABLE_QUICK_EDIT_MODE: u32       = 0x0040;

    const KEY_EVENT: u16                     = 0x0001;
    const MOUSE_EVENT: u16                   = 0x0002;
    const WINDOW_BUFFER_SIZE_EVENT: u16      = 0x0004;

    const WAIT_OBJECT_0: u32 = 0x00000000;
    const WAIT_TIMEOUT: u32  = 0x00000102;

    // ── Win32 structs ────────────────────────────────────────────────────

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
    struct MOUSE_EVENT_RECORD {
        mouse_x: i16,
        mouse_y: i16,
        button_state: u32,
        control_key_state: u32,
        event_flags: u32,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct WINDOW_BUFFER_SIZE_RECORD {
        size_x: i16,
        size_y: i16,
    }

    #[repr(C)]
    struct INPUT_RECORD {
        event_type: u16,
        _pad: u16,
        data: [u8; 16], // largest variant (KEY_EVENT_RECORD / MOUSE_EVENT_RECORD)
    }

    // ── Win32 imports ────────────────────────────────────────────────────

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(nStdHandle: u32) -> *mut c_void;
        fn GetConsoleMode(h: *mut c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(h: *mut c_void, mode: u32) -> i32;
        // *mut c_void buffer to match the declaration in platform.rs: the two
        // modules each define their own INPUT_RECORD view of the same ABI.
        fn ReadConsoleInputW(
            h: *mut c_void,
            buf: *mut c_void,
            len: u32,
            read: *mut u32,
        ) -> i32;
        fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32;
    }

    // ── Native MOUSE_EVENT → crossterm Event conversion ──────────────────

    const FROM_LEFT_1ST: u32 = 0x0001;
    const RIGHTMOST: u32     = 0x0002;
    const FROM_LEFT_2ND: u32 = 0x0004;
    const ME_MOVED: u32      = 0x0001;
    const ME_WHEELED: u32    = 0x0004;

    fn convert_native_mouse(rec: &MOUSE_EVENT_RECORD) -> Option<Event> {
        let col = rec.mouse_x.max(0) as u16;
        let row = rec.mouse_y.max(0) as u16;
        let mods = {
            let s = rec.control_key_state;
            let mut m = KeyModifiers::empty();
            if s & 0x0010 != 0 { m |= KeyModifiers::SHIFT; } // SHIFT_PRESSED
            if s & (0x0001 | 0x0002) != 0 { m |= KeyModifiers::ALT; } // LEFT/RIGHT_ALT
            if s & (0x0004 | 0x0008) != 0 { m |= KeyModifiers::CONTROL; } // LEFT/RIGHT_CTRL
            m
        };

        if rec.event_flags & ME_WHEELED != 0 {
            let delta = (rec.button_state >> 16) as i16;
            let kind = if delta > 0 { MouseEventKind::ScrollUp } else { MouseEventKind::ScrollDown };
            return Some(Event::Mouse(MouseEvent { kind, column: col, row, modifiers: mods }));
        }

        if rec.event_flags & ME_MOVED != 0 {
            if rec.button_state & FROM_LEFT_1ST != 0 {
                return Some(Event::Mouse(MouseEvent { kind: MouseEventKind::Drag(MouseButton::Left), column: col, row, modifiers: mods }));
            }
            if rec.button_state & RIGHTMOST != 0 {
                return Some(Event::Mouse(MouseEvent { kind: MouseEventKind::Drag(MouseButton::Right), column: col, row, modifiers: mods }));
            }
            return Some(Event::Mouse(MouseEvent { kind: MouseEventKind::Moved, column: col, row, modifiers: mods }));
        }

        if rec.button_state & FROM_LEFT_1ST != 0 {
            return Some(Event::Mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: col, row, modifiers: mods }));
        }
        if rec.button_state & RIGHTMOST != 0 {
            return Some(Event::Mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Right), column: col, row, modifiers: mods }));
        }
        if rec.button_state & FROM_LEFT_2ND != 0 {
            return Some(Event::Mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Middle), column: col, row, modifiers: mods }));
        }

        // button_state == 0  → all buttons released
        if rec.button_state == 0 && rec.event_flags == 0 {
            return Some(Event::Mouse(MouseEvent { kind: MouseEventKind::Up(MouseButton::Left), column: col, row, modifiers: mods }));
        }

        None
    }

    // ── Setup + thread spawn ─────────────────────────────────────────────

    let (tx, rx) = mpsc::sync_channel::<Event>(1024);

    // ── Startup diagnostics ──────────────────────────────────────────────
    ssh_debug_log("=== psmux SSH input module starting ===");
    // Log Windows version (honours PSMUX_FAKE_WIN_BUILD via windows_build_number).
    {
        let build = windows_build_number();
        ssh_debug_log(&format!(
            "Windows build {}",
            build.map_or_else(|| "unknown".to_string(), |b| b.to_string()),
        ));
        // ConPTY mouse support requires Windows 11 build 22523+.
        // On older builds, ConPTY's VT parser discards SGR mouse input
        // sequences and does not forward DECSET to the SSH client — and an
        // inbound SGR mouse report can fast-fail conhost (issue #457), so we
        // must not enable mouse there at all (see send_mouse_enable).
        if conpty_mouse_supported() {
            ssh_debug_log("ConPTY build >= 22523 — mouse over SSH should be supported");
        } else {
            ssh_debug_log(&format!(
                "WARNING: Windows build {} < {} — ConPTY does NOT support \
                 mouse over SSH. Mouse reporting stays disabled (issue #457). \
                 Upgrade to Windows 11 22H2+ for SSH mouse support.",
                build.map_or_else(|| "unknown".to_string(), |b| b.to_string()),
                CONPTY_MOUSE_MIN_BUILD,
            ));
        }
    }
    // Log which SSH env vars are set; their values only with PSMUX_SSH_DEBUG=1.
    let verbose_env = ssh_verbose();
    for var in &["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"] {
        if let Ok(val) = std::env::var(var) {
            if verbose_env {
                ssh_debug_log(&format!("  {}={}", var, val));
            } else {
                ssh_debug_log(&format!("  {} is set", var));
            }
        }
    }

    // Configure console stdin for VT input *before* spawning the thread so
    // any error is reported synchronously.
    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if handle.is_null() || handle == (-1isize) as *mut c_void {
        return Err(io::Error::new(io::ErrorKind::Other, "GetStdHandle(STDIN) failed"));
    }

    let mut orig_mode: u32 = 0;
    if unsafe { GetConsoleMode(handle, &mut orig_mode) } == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("GetConsoleMode failed (err {})", io::Error::last_os_error()),
        ));
    }

    // ENABLE_VIRTUAL_TERMINAL_INPUT (0x0200) is CRITICAL for SSH mouse.
    // Without it, ConPTY's input parser intercepts CSI sequences from the
    // SSH data stream (including SGR mouse \x1b[<…M) and discards those it
    // doesn't recognise.  With VTI, ConPTY passes raw bytes through as
    // KEY_EVENT records with u_char set, which our VT parser reassembles.
    //
    // This must run AFTER crossterm's enable_raw_mode() and
    // EnableMouseCapture so our SetConsoleMode has the final word.
    let new_mode = (orig_mode
        & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT | ENABLE_QUICK_EDIT_MODE))
        | ENABLE_VIRTUAL_TERMINAL_INPUT
        | ENABLE_WINDOW_INPUT
        | ENABLE_MOUSE_INPUT
        | ENABLE_EXTENDED_FLAGS;

    if unsafe { SetConsoleMode(handle, new_mode) } == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!(
                "SetConsoleMode(+VTI) failed (err {})",
                io::Error::last_os_error()
            ),
        ));
    }

    // Verify the mode actually stuck (some ConPTY implementations may
    // silently ignore VTI).
    let mut actual_mode: u32 = 0;
    if unsafe { GetConsoleMode(handle, &mut actual_mode) } != 0 {
        let vti_ok = actual_mode & ENABLE_VIRTUAL_TERMINAL_INPUT != 0;
        ssh_debug_log(&format!(
            "Console mode: orig=0x{:04X} requested=0x{:04X} actual=0x{:04X} VTI={}",
            orig_mode, new_mode, actual_mode, if vti_ok { "YES" } else { "NO" },
        ));
        if !vti_ok {
            ssh_debug_log("WARNING: VTI not set — ConPTY may swallow mouse sequences");
        }
    } else {
        ssh_debug_log("WARNING: re-read GetConsoleMode failed after SetConsoleMode");
    }

    // ── Spawn the reader thread ────────────────────────────────────────
    // The console handle is process-global and remains
    // valid for the entire process lifetime.  We pass it as usize (which is
    // Send) and cast back inside the thread.
    let handle_val = handle as usize;
    std::thread::Builder::new()
        .name("ssh-vt-input".into())
        .spawn(move || {
            let handle = handle_val as *mut c_void;
            let mut parser = VtParser::new_live();
            let mut records: Vec<INPUT_RECORD> = Vec::with_capacity(64);
            records.resize_with(64, || unsafe { std::mem::zeroed() });

            // Escape-timeout: escape-time as tmux honours it, with only a
            // sanity ceiling (ssh_escape_wait_ms, issue #1139), read afresh
            // each pass so a changed option takes effect live.

            let mut alive = true;
            let verbose = ssh_verbose();
            let mut total_records: u64 = 0;
            let mut key_char_count: u64 = 0;
            let mut key_vk_count: u64 = 0;
            let mut mouse_count: u64 = 0;
            let mut loop_count: u64 = 0;

            ssh_debug_log(&format!("Reader thread started (verbose={})", verbose));

            loop {
                loop_count += 1;
                // Dynamic timeout: short when the parser has a pending Esc
                // or is inside a paste (need to detect stale paste quickly).
                let wait_ms = if parser.has_pending_escape() {
                    ssh_escape_wait_ms() as u32
                } else if parser.is_in_paste() || parser.state == PS::PasteDrain {
                    200 // check paste timeout / drain expiry frequently
                } else {
                    500
                };
                let wait = unsafe { WaitForSingleObject(handle, wait_ms) };

                if wait == WAIT_TIMEOUT {
                    // Heartbeat every ~60 loops (≈30 s at 500 ms timeout)
                    if loop_count % 60 == 0 {
                        ssh_debug_log(&format!(
                            "heartbeat: loops={} records={} chars={} vk={} mouse={}",
                            loop_count, total_records, key_char_count, key_vk_count, mouse_count,
                        ));
                        // Verify VTI is still set — ConPTY or other processes can
                        // clear it, which silently breaks mouse input over SSH.
                        let mut cur_mode: u32 = 0;
                        if unsafe { GetConsoleMode(handle, &mut cur_mode) } != 0 {
                            if cur_mode & ENABLE_VIRTUAL_TERMINAL_INPUT == 0 {
                                ssh_debug_log("WARNING: VTI cleared! Re-enabling...");
                                let fixed = cur_mode | ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_MOUSE_INPUT;
                                unsafe { SetConsoleMode(handle, fixed) };
                            }
                        }
                    }
                    // Flush pending Esc (if any) as a standalone keypress.
                    parser.flush_escape(&mut |evt| {
                        if tx.send(evt).is_err() { alive = false; }
                    });
                    // Flush stale paste if the close sequence never arrived
                    // (issue #197: prevents terminal from hanging forever).
                    parser.flush_stale_paste(&mut |evt| {
                        if tx.send(evt).is_err() { alive = false; }
                    });
                    if !alive { break; }
                    continue;
                }

                if wait != WAIT_OBJECT_0 {
                    break; // handle error / abandoned
                }

                let mut count: u32 = 0;
                let ok = unsafe {
                    ReadConsoleInputW(
                        handle,
                        records.as_mut_ptr() as *mut _,
                        records.len() as u32,
                        &mut count,
                    )
                };
                if ok == 0 || count == 0 {
                    break;
                }

                for i in 0..count as usize {
                    let rec = &records[i];
                    total_records += 1;
                    match rec.event_type {
                        KEY_EVENT => {
                            let key = unsafe { &*(rec.data.as_ptr() as *const KEY_EVENT_RECORD) };
                            // Skip key-up events, except the Alt UP that
                            // carries an Alt code character (issue #766: an
                            // em dash written by node-pty arrives that way
                            // even with VT input on, and was dropped here).
                            if key.key_down == 0
                                && !crate::console_tap::alt_code_release_char(false, key.virtual_key_code, key.u_char)
                            {
                                continue;
                            }

                            if verbose {
                                ssh_debug_log(&format!(
                                    "KEY vk=0x{:04X} scan=0x{:04X} u_char=0x{:04X}({}) ctrl=0x{:08X}",
                                    key.virtual_key_code, key.virtual_scan_code,
                                    key.u_char, char::from_u32(key.u_char as u32).unwrap_or('.'),
                                    key.control_key_state,
                                ));
                            }

                            if key.u_char != 0 {
                                key_char_count += 1;
                                if let Some(ch) = decode_utf16_unit(key.u_char, &mut parser.hi_sur) {
                                    parser.feed(ch, &mut |evt| {
                                        if verbose {
                                            ssh_debug_log(&format!("  → emit(char): {:?}", evt));
                                        }
                                        // Always log mouse events (key diagnostic)
                                        if !verbose && matches!(evt, Event::Mouse(_)) {
                                            ssh_debug_log(&format!("MOUSE via VT parser: {:?}", evt));
                                        }
                                        if tx.send(evt).is_err() { alive = false; }
                                    });
                                }
                            } else {
                                key_vk_count += 1;
                                // When the parser is inside a bracketed-paste
                                // sequence, a VK_ESCAPE (u_char=0) must be fed
                                // to the VT parser as '\x1b' so the close-
                                // sequence detector can recognise \x1b[201~.
                                // ConPTY may deliver the ESC from the paste
                                // close marker as a VK event (bypassing the VT
                                // parser), which would leave the parser stuck
                                // in Paste state and cause the trailing '~' to
                                // leak as a visible character (issue #197).
                                if parser.is_in_paste() && key.virtual_key_code == 0x1B {
                                    if verbose {
                                        ssh_debug_log("  VK_ESCAPE in paste state → feeding \\x1b to parser");
                                    }
                                    parser.feed('\x1b', &mut |evt| {
                                        if verbose {
                                            ssh_debug_log(&format!("  → emit(paste-esc): {:?}", evt));
                                        }
                                        if tx.send(evt).is_err() { alive = false; }
                                    });
                                } else {
                                    parser.cancel_escape();

                                    let mods = vk_modifiers(key.control_key_state);
                                    if let Some((code, folded)) =
                                        vk_nul_to_ctrl_space(key.virtual_key_code, mods)
                                    {
                                        let evt = make_key(code, folded);
                                        if verbose {
                                            ssh_debug_log(&format!("  → emit(nul-fold): {:?}", evt));
                                        }
                                        if tx.send(evt).is_err() { alive = false; }
                                    } else if let Some(code) = vk_to_keycode(key.virtual_key_code) {
                                        let evt = make_key(code, mods);
                                        if verbose {
                                            ssh_debug_log(&format!("  → emit(vk): {:?}", evt));
                                        }
                                        if tx.send(evt).is_err() { alive = false; }
                                    }
                                }
                            }
                        }
                        WINDOW_BUFFER_SIZE_EVENT => {
                            let w = unsafe {
                                &*(rec.data.as_ptr() as *const WINDOW_BUFFER_SIZE_RECORD)
                            };
                            ssh_debug_log(&format!("RESIZE {}x{}", w.size_x, w.size_y));
                            let _ = tx.send(Event::Resize(w.size_x as u16, w.size_y as u16));
                        }
                        MOUSE_EVENT => {
                            mouse_count += 1;
                            let m = unsafe {
                                &*(rec.data.as_ptr() as *const MOUSE_EVENT_RECORD)
                            };
                            ssh_debug_log(&format!(
                                "NATIVE MOUSE ({},{}) btn=0x{:X} flags=0x{:X}",
                                m.mouse_x, m.mouse_y, m.button_state, m.event_flags,
                            ));
                            if let Some(evt) = convert_native_mouse(m) {
                                let _ = tx.send(evt);
                            }
                        }
                        other => {
                            if verbose {
                                ssh_debug_log(&format!("OTHER event_type={}", other));
                            }
                        }
                    }

                    if !alive { break; }
                }

                // After processing all records from this batch, flush any
                // pending escape if no more input is immediately available.
                if parser.has_pending_escape() {
                    let peek_wait = unsafe { WaitForSingleObject(handle, ssh_escape_wait_ms() as u32) };
                    if peek_wait == WAIT_TIMEOUT {
                        parser.flush_escape(&mut |evt| {
                            if tx.send(evt).is_err() { alive = false; }
                        });
                    }
                    // If WAIT_OBJECT_0 → more input arriving, continue loop
                    // and the escape will be resolved with the next batch.
                }

                // When the parser just entered Paste state, re-verify that
                // VTI is still enabled.  ConPTY or other processes can clear
                // it, which causes the close sequence (\x1b[201~) to be
                // interpreted as a CSI sequence instead of passed through
                // as raw bytes (issue #197).
                if parser.needs_vti_recheck {
                    parser.needs_vti_recheck = false;
                    let mut cur_mode: u32 = 0;
                    if unsafe { GetConsoleMode(handle, &mut cur_mode) } != 0 {
                        if cur_mode & ENABLE_VIRTUAL_TERMINAL_INPUT == 0 {
                            ssh_debug_log("VTI cleared at paste-start! Re-enabling...");
                            let fixed = cur_mode | ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_MOUSE_INPUT;
                            unsafe { SetConsoleMode(handle, fixed) };
                        }
                    }
                }

                if !alive { break; }
            }
        })?;

    Ok(rx)
}

/// Test-only window onto the VT input parser.
///
/// `VtParser` and its `feed` are private, and the #610 regression tests live
/// beside the rest of that issue's unit tests rather than in this module, so
/// they need one narrow accessor to pin what a single input byte decodes to.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// Feed one byte through a fresh parser and return the first key event it
    /// produces, as a `(code, modifiers)` pair.
    pub(crate) fn decode_vt_byte(b: u8) -> Option<(KeyCode, KeyModifiers)> {
        let mut parser = VtParser::new();
        let mut out: Option<(KeyCode, KeyModifiers)> = None;
        let mut sink = |e: Event| {
            if let Event::Key(k) = e {
                if out.is_none() {
                    out = Some((k.code, k.modifiers));
                }
            }
        };
        parser.feed(b as char, &mut sink);
        out
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_ssh_vt_paste.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests-rs/test_issue642_vt_ctrl_j.rs"]
mod tests_issue642_vt_ctrl_j;

#[cfg(test)]
#[path = "../tests-rs/test_issue1139_ssh_split_mouse.rs"]
mod tests_issue1139_ssh_split_mouse;

#[cfg(test)]
#[path = "../tests-rs/test_issue598_paste_lf.rs"]
mod tests_issue598_paste_lf;

#[cfg(test)]
#[path = "../tests-rs/test_issue457_ssh_mouse_build_gate.rs"]
mod tests_issue457_ssh_mouse_build_gate;

#[cfg(test)]
#[path = "../tests-rs/test_issue616_vt_unicode_key.rs"]
mod tests_issue616_vt_unicode_key;

#[cfg(test)]
#[path = "../tests-rs/test_issue573_mouse_force_override.rs"]
mod tests_issue573_mouse_force_override;

#[cfg(test)]
#[path = "../tests-rs/test_issue597_mouse_keepalive_reassert.rs"]
mod tests_issue597_mouse_keepalive_reassert;

#[cfg(test)]
#[path = "../tests-rs/test_windows10_ssh_mouse.rs"]
mod tests_windows10_ssh_mouse;

#[cfg(test)]
#[path = "../tests-rs/test_pr468_wezterm_vt_input.rs"]
mod tests_pr468_wezterm_vt_input;

#[cfg(test)]
#[path = "../tests-rs/test_issue787_alacritty_vt_input.rs"]
mod tests_issue787_alacritty_vt_input;

#[cfg(test)]
#[path = "../tests-rs/test_issue902_conemu_bracketed_paste.rs"]
mod tests_issue902_conemu_bracketed_paste;

#[cfg(test)]
#[cfg(windows)]
#[path = "../tests-rs/test_issue508_wezterm_vt_cspace.rs"]
mod tests_issue508_wezterm_vt_cspace;

#[cfg(test)]
#[path = "../tests-rs/test_issue611_shift_enter_event_modifiers.rs"]
mod tests_issue611_shift_enter_event_modifiers;

#[cfg(test)]
#[path = "../tests-rs/test_extended_keys_csi_u.rs"]
mod tests_extended_keys_csi_u;

// ─── Raw VT pipe client input — issue #474 / Windows 10 SSH ────────────────
//
// Under mintty (Git Bash, MSYS2) the client's stdin is a Cygwin pty: a named
// pipe carrying raw VT bytes, not a console. Console input APIs fail on it
// (`ReadConsoleInputW`/`SetConsoleMode` → ERROR_INVALID_FUNCTION), which used
// to kill the client with "psmux: Incorrect function". This reader consumes
// the pipe directly with `ReadFile` and feeds the same `VtParser` the SSH
// path uses, so keys, mouse, paste, and focus events all decode identically.
//
// `ssh -T windows-host psmux attach` also gives psmux anonymous stdin/stdout
// pipes instead of a ConPTY. This is the reliable Win10 mouse path: ConPTY is
// absent, so DECSET mouse registration reaches the client terminal and its SGR
// reports reach this parser byte-for-byte. The SSH environment distinguishes
// that interactive pipe from an unrelated redirected local stdin.

/// True when stdin is a raw VT pipe supplied by Cygwin/MSYS or by an SSH
/// session with remote PTY allocation disabled (`ssh -T`). The NT pipe name
/// identifies Cygwin/MSYS; anonymous SSH pipes are selected only when SSH
/// environment variables are present. `PSMUX_PIPE_VT=1|0` forces the answer.
#[cfg(windows)]
pub fn stdin_is_vt_pipe() -> bool {
    match std::env::var("PSMUX_PIPE_VT").ok().as_deref() {
        Some("1") => return true,
        Some("0") => return false,
        _ => {}
    }
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(n: u32) -> *mut c_void;
        fn GetFileType(h: *mut c_void) -> u32;
        fn GetFileInformationByHandleEx(
            h: *mut c_void,
            class: u32,
            info: *mut c_void,
            size: u32,
        ) -> i32;
    }
    const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    const FILE_TYPE_PIPE: u32 = 3;
    const FILE_NAME_INFO: u32 = 2;
    unsafe {
        let h = GetStdHandle(STD_INPUT_HANDLE);
        if h.is_null() || h == (-1isize) as *mut c_void {
            return false;
        }
        if GetFileType(h) != FILE_TYPE_PIPE {
            return false;
        }
        if is_ssh_session() {
            return true;
        }
        // FILE_NAME_INFO: u32 byte length followed by the UTF-16 name.
        let mut buf = [0u8; 1024];
        if GetFileInformationByHandleEx(h, FILE_NAME_INFO, buf.as_mut_ptr() as *mut c_void, buf.len() as u32) == 0 {
            return false;
        }
        let byte_len = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        let units = (byte_len / 2).min((buf.len() - 4) / 2);
        let name_utf16: Vec<u16> = buf[4..4 + units * 2]
            .chunks_exact(2)
            .map(|c| u16::from_ne_bytes([c[0], c[1]]))
            .collect();
        let name = String::from_utf16_lossy(&name_utf16).to_ascii_lowercase();
        (name.contains("msys-") || name.contains("cygwin-")) && name.contains("-pty")
    }
}

#[cfg(not(windows))]
pub fn stdin_is_vt_pipe() -> bool {
    false
}

/// Marks the client as running in raw VT pipe mode so other client
/// code — the periodic size query in the render loop — can key off it.
static PIPE_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn pipe_mode_active() -> bool {
    PIPE_MODE.load(std::sync::atomic::Ordering::SeqCst)
}

/// Write raw bytes straight to the stdout pipe, bypassing the TUI writer.
/// Used for out-of-band queries (XTWINOPS size, DECSET mouse) in pipe mode.
/// Called only from the client render thread, so writes never interleave
/// with a frame flush.
#[cfg(windows)]
pub fn pipe_stdout_write(bytes: &[u8]) {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(n: u32) -> *mut c_void;
        fn WriteFile(
            h: *mut c_void,
            buf: *const u8,
            len: u32,
            written: *mut u32,
            ovl: *mut c_void,
        ) -> i32;
    }
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    unsafe {
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        if h.is_null() || h == (-1isize) as *mut c_void {
            return;
        }
        let mut offset = 0;
        while offset < bytes.len() {
            let chunk_len = (bytes.len() - offset).min(u32::MAX as usize) as u32;
            let mut written: u32 = 0;
            let ok = WriteFile(
                h,
                bytes.as_ptr().add(offset),
                chunk_len,
                &mut written,
                std::ptr::null_mut(),
            );
            if ok == 0 || written == 0 {
                break;
            }
            offset += written as usize;
        }
    }
}

#[cfg(not(windows))]
pub fn pipe_stdout_write(_bytes: &[u8]) {}

/// Ask the terminal for its text-area size (XTWINOPS `CSI 18 t`). The reply
/// (`CSI 8 ; rows ; cols t`) arrives on stdin and is handled by the VT
/// parser, which updates the backend size override and emits a Resize event.
pub fn request_pipe_terminal_size() {
    pipe_stdout_write(b"\x1b[18t");
}

/// Enable the VT modes psmux needs from a pipe-mode terminal: SGR mouse
/// reporting, focus events, and bracketed paste. The pipe connects directly
/// to mintty or the SSH channel (no ConPTY in the path), so the issue #457
/// build gating that applies to SSH-over-ConPTY does not apply here.
pub fn pipe_send_modes_enable() {
    pipe_stdout_write(b"\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?1004h\x1b[?2004h");
}

/// Spawn the pipe-mode VT reader: raw `ReadFile` on the stdin pipe, streamed
/// through incremental UTF-8 decoding into the shared [`VtParser`]. Size
/// reports (`CSI 8;r;c t`) additionally update the pipe size override before
/// the Resize event is forwarded, so the next `terminal.autoresize()` sees
/// the new dimensions.
#[cfg(windows)]
fn start_pipe_reader() -> io::Result<std::sync::mpsc::Receiver<Event>> {
    use std::ffi::c_void;
    use std::sync::mpsc;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(n: u32) -> *mut c_void;
        fn ReadFile(h: *mut c_void, buf: *mut u8, len: u32, read: *mut u32, ovl: *mut c_void) -> i32;
        // *mut u8 buffer to match the PeekNamedPipe declarations in main.rs
        // (clashing_extern_declarations).
        fn PeekNamedPipe(
            h: *mut c_void,
            buf: *mut u8,
            len: u32,
            read: *mut u32,
            avail: *mut u32,
            left: *mut u32,
        ) -> i32;
    }
    const STD_INPUT_HANDLE: u32 = -10i32 as u32;

    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) } as isize;
    if handle == 0 || handle == -1 {
        return Err(io::Error::new(io::ErrorKind::Other, "GetStdHandle(STDIN) failed"));
    }

    PIPE_MODE.store(true, std::sync::atomic::Ordering::SeqCst);
    let (tx, rx) = mpsc::sync_channel::<Event>(1024);
    ssh_debug_log("pipe reader starting (raw VT pipe mode)");

    std::thread::spawn(move || {
        let handle = handle as *mut c_void;
        let mut parser = VtParser::new_live();
        let mut pending = Vec::<u8>::new(); // incomplete UTF-8 tail
        let mut buf = [0u8; 4096];
        let mut emit = |evt: Event| {
            if let Event::Resize(cols, rows) = evt {
                crate::platform::set_pipe_term_size(cols, rows);
            }
            if ssh_verbose() {
                ssh_debug_log(&format!("pipe event: {:?}", evt));
            }
            let _ = tx.try_send(evt);
        };
        let mut esc_since: Option<std::time::Instant> = None;
        loop {
            // Blocking ReadFile is the primary wait — PeekNamedPipe polling
            // proved unreliable on MSYS pty pipes (it reported no data after
            // the first read even as bytes queued, wedging all input). Peek
            // is used only transiently, while the parser holds state that
            // must be able to time out: a pending lone ESC (a real Escape
            // keypress) or an open bracketed paste missing its terminator.
            if parser.has_pending_escape() || parser.is_in_paste() {
                let mut avail: u32 = 0;
                let peek_ok = unsafe {
                    PeekNamedPipe(handle, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut())
                };
                if peek_ok == 0 {
                    ssh_debug_log(&format!("pipe reader: PeekNamedPipe failed ({}), exiting", io::Error::last_os_error()));
                    break;
                }
                if avail == 0 {
                    if parser.has_pending_escape() {
                        let since = esc_since.get_or_insert_with(std::time::Instant::now);
                        if since.elapsed().as_millis() >= 50 {
                            parser.flush_escape(&mut emit);
                            esc_since = None;
                        }
                    }
                    parser.flush_stale_paste(&mut emit);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
            }
            esc_since = None;
            let mut read: u32 = 0;
            let ok = unsafe { ReadFile(handle, buf.as_mut_ptr(), buf.len() as u32, &mut read, std::ptr::null_mut()) };
            if ok == 0 || read == 0 {
                ssh_debug_log(&format!("pipe reader: ReadFile ended (ok={} read={}), exiting", ok, read));
                break;
            }
            if ssh_verbose() {
                ssh_debug_log(&format!("pipe reader: {} bytes: {:?}", read, String::from_utf8_lossy(&buf[..read.min(64) as usize])));
            }
            pending.extend_from_slice(&buf[..read as usize]);
            // Decode as much complete UTF-8 as possible; keep the tail.
            let consumed = match std::str::from_utf8(&pending) {
                Ok(s) => {
                    for ch in s.chars() {
                        parser.feed(ch, &mut emit);
                    }
                    pending.len()
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if valid > 0 {
                        let s = unsafe { std::str::from_utf8_unchecked(&pending[..valid]) };
                        for ch in s.chars() {
                            parser.feed(ch, &mut emit);
                        }
                    }
                    match e.error_len() {
                        // Genuinely invalid bytes: skip them.
                        Some(bad) => valid + bad,
                        // Incomplete sequence: wait for more bytes.
                        None => valid,
                    }
                }
            };
            pending.drain(..consumed);
        }
    });

    Ok(rx)
}

impl InputSource {
    /// Input source for a client attached over a Cygwin/MSYS pty (issue #474)
    /// or an SSH channel without a remote PTY: VT byte stream from stdin.
    /// Falls back to crossterm if the reader cannot start.
    pub fn new_pipe() -> io::Result<Self> {
        #[cfg(windows)]
        {
            match start_pipe_reader() {
                Ok(rx) => Ok(InputSource::Ssh { rx }),
                Err(e) => {
                    ssh_debug_log(&format!("pipe VT input init failed: {}; falling back to crossterm", e));
                    Ok(InputSource::crossterm())
                }
            }
        }
        #[cfg(not(windows))]
        {
            Ok(InputSource::crossterm())
        }
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_issue658_frame_wake_escape.rs"]
mod test_issue658_frame_wake_escape;

#[cfg(test)]
#[path = "../tests-rs/test_issue841_escape_no_hold.rs"]
mod test_issue841_escape_no_hold;

#[cfg(test)]
#[path = "../tests-rs/test_user_keys_vt.rs"]
mod test_user_keys_vt;
