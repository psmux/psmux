//! Spare shells stay out of the user's way while they boot, and out of
//! memory once they sit idle.
//!
//! Measured in the 4 processor farm VMs (r27-perf, 2026-12-16):
//!
//! 1. A booting pwsh is not one busy thread but three or four (JIT, GC,
//!    tiered compilation), for 0.45 to 0.75 s of CPU, and nothing psmux
//!    passes it makes that cheaper: bare `pwsh -NoLogo -NoProfile` 484 ms,
//!    with the psmux init 562 ms. A surge at normal class puts about thirty
//!    runnable threads on four processors, and a short process started
//!    meanwhile waits a whole round of that queue at every wake up: 43 ms
//!    alone, 408 ms beside seven normal class boots (599 ms on a loaded
//!    machine), 36 ms beside seven BELOW NORMAL boots. That short process is
//!    the `psmux new-window` a script has just run, and the script's own
//!    shell. Running the command itself above normal buys 30% at most
//!    (its parent still queues), a boot cap counts processes where threads
//!    queue, and holding each boot on one processor spreads the waits.
//!
//! 2. Below normal is not free: a batch of spares then boots about a third
//!    slower even on a quiet machine (whatever runs at normal class goes
//!    first, Defender's scan of those very boots included) and four times
//!    slower beside a load, and a spare raised to normal at its claim outruns
//!    the rest of its batch, so one wait of a second becomes five waits of
//!    150 to 500 ms. When nobody runs commands there is nothing to protect:
//!    an attached client is above normal already (#608), and a key binding's
//!    user is looking at the new pane, waiting for its prompt.
//!
//! So the class of a surge CAN follow who creates the panes
//! (`PSMUX_WARM_SURGE_CLASS=auto`; the default keeps the normal class surge
//! for everyone, see [`surge_class`]). Creations sent by
//! a `psmux` command ([`note_oneshot_creation`]) then boot the surge below normal,
//! and a spare claimed while still booting keeps that class until its prompt
//! shows ([`raise_when_booted`]), so a batch matures together. Creations
//! from an attached client or another socket client keep the normal class
//! surge. Spares outside a surge boot below normal either way, as before.
//!
//! And the memory (opt in, `PSMUX_WARM_TRIM_MS`): a pwsh at its prompt holds
//! 94 MB of working set, nearly
//! all of it pages its startup touched once. Handing an idle spare's working
//! set back (`EmptyWorkingSet`) leaves 3 MB resident; the first command typed
//! after a claim took 152 ms against 151 ms (VM, N=8), the second the same,
//! and the pane then lives in 34 MB instead of 90 MB. Only pool spares are
//! trimmed, never a pane: with a server's own first pane trimmed too,
//! test_keystroke_latency_gate's p99 over 40 keys reached 8 to 11.6 ms in 4
//! of 18 runs (1 of 18 untrimmed), the first keys after the trim paying its
//! soft faults.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long a spare claimed while booting keeps the speculative class when
/// its prompt has not shown yet. A batch of three boots in about a second in
/// a 4 processor VM; at 600 ms the claimed spare was raised mid boot and the
/// gate's ten creations showed 4 to 7 waits over 150 ms, at 1500 ms 2 to 3.
pub const CLAIM_RAISE_DEFAULT: Duration = Duration::from_millis(1500);

/// A delay for `PSMUX_WARM_TRIM_MS` that the measurements here used: long
/// enough for what a shell still does after its first prompt (PSReadLine
/// reads its history), short enough that a pool fills and trims within
/// seconds of a launch.
pub const TRIM_AFTER_SUGGESTED: Duration = Duration::from_millis(2000);

/// An opt in millisecond knob: unset, unreadable or zero is off.
pub fn ms_opt_in(raw: Option<&str>) -> Option<Duration> {
    match raw.map(str::trim).and_then(|v| v.parse::<u64>().ok()) {
        Some(n) if n > 0 => Some(Duration::from_millis(n)),
        _ => None,
    }
}

/// A millisecond knob: unset or unreadable gives `default`, zero gives `None`.
pub fn ms_knob(raw: Option<&str>, default: Duration) -> Option<Duration> {
    match raw.map(str::trim).and_then(|v| v.parse::<u64>().ok()) {
        Some(0) => None,
        Some(n) => Some(Duration::from_millis(n)),
        None => Some(default),
    }
}

/// `PSMUX_WARM_SURGE_CLASS`, read when the server starts:
///
/// - unset or `normal` (the default): surge spares boot at the class of the
///   panes being created, whoever creates them, as they always did.
/// - `auto`: the class follows who creates the panes ([`cli_driven`]): below
///   normal while `psmux` commands do, normal for key bindings and socket
///   clients.
/// - `below`: below normal for every creator.
///
/// `Some(class is below)` for a fixed class, `None` for `auto`.
///
/// Normal is the default because below normal is not free: in command driven
/// runs on a 4 processor VM a pane's prompt p50 with a settled pool went
/// from 71 to 97 ms and the eight prompts of a burst from 1555 to 2259 ms,
/// while the commands themselves went from 1541 to 519 ms (4323 to 1099 ms
/// beside a load). Which matters more is the user's call.
pub fn surge_class(raw: Option<&str>) -> Option<bool> {
    match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("below") => Some(true),
        Some("auto") => None,
        _ => Some(false),
    }
}

fn surge_class_knob() -> Option<bool> {
    static V: OnceLock<Option<bool>> = OnceLock::new();
    *V.get_or_init(|| surge_class(std::env::var("PSMUX_WARM_SURGE_CLASS").ok().as_deref()))
}

/// How long one creation sent by a `psmux` command keeps the pool treating
/// the run as command driven. Longer than a surge is held open
/// (`WARM_SURGE_HOLD`), so the class cannot flip inside one.
pub const CLI_DRIVEN_HOLD: Duration = Duration::from_secs(10);

static CLI_DRIVEN_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Whether the image on the other end of a one shot connection is the psmux
/// command itself (under any of its three names).
pub fn is_cli_image(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    matches!(stem, "psmux" | "pmux" | "tmux")
}

/// A `new-window` or `split-window` arrived on a one shot connection. When
/// the sender is a `psmux` command (not an attached client's key binding,
/// which comes over its persistent connection, and not another program
/// speaking the socket protocol), somebody's script is starting processes
/// right now and will start the next one in milliseconds: what a surge at
/// normal class starves is exactly that. Remember it for [`CLI_DRIVEN_HOLD`].
///
/// Runs on the connection's own thread while the command still waits for
/// its reply, so the sender is still there to be looked up; one lookup
/// (about a TCP table read) per half hold, not per creation.
pub fn note_oneshot_creation(peer_port: u16, our_port: u16) {
    if surge_class_knob().is_some() {
        return;
    }
    let now = now_ms();
    let half = CLI_DRIVEN_HOLD.as_millis() as u64 / 2;
    if CLI_DRIVEN_UNTIL_MS.load(Ordering::Relaxed) > now + half {
        return;
    }
    let is_cli = crate::platform::process_kill::loopback_peer_pid(peer_port, our_port)
        .and_then(crate::platform::process_info::get_process_name)
        .map(|n| is_cli_image(&n))
        .unwrap_or(false);
    if is_cli {
        CLI_DRIVEN_UNTIL_MS.store(now_ms() + CLI_DRIVEN_HOLD.as_millis() as u64, Ordering::Relaxed);
        crate::warm_trace!("pool: creations are command driven, spares boot below normal in a surge too");
    }
}

/// Whether panes are being created by `psmux` commands right now.
pub fn cli_driven() -> bool {
    now_ms() < CLI_DRIVEN_UNTIL_MS.load(Ordering::Relaxed)
}

/// Whether surge spares boot below normal like every other spare: when the
/// run of creations is command driven, or `PSMUX_WARM_SURGE_CLASS=below`.
pub fn surge_below() -> bool {
    surge_class_knob().unwrap_or_else(cli_driven)
}

/// How long a spare claimed while booting waits for its prompt before it is
/// raised: `PSMUX_WARM_CLAIM_RAISE_MS` (0 raises at the claim), else
/// [`CLAIM_RAISE_DEFAULT`] while surge spares boot below normal, and at the
/// claim while they boot at normal class (nothing to keep together then).
pub fn claim_raise_delay() -> Option<Duration> {
    static RAW: OnceLock<Option<String>> = OnceLock::new();
    let raw = RAW.get_or_init(|| std::env::var("PSMUX_WARM_CLAIM_RAISE_MS").ok());
    if raw.is_none() && !surge_below() {
        return None;
    }
    ms_knob(raw.as_deref(), CLAIM_RAISE_DEFAULT)
}

/// How long after its prompt an idle spare shell is trimmed:
/// `PSMUX_WARM_TRIM_MS=<ms>`, read when the server starts. Opt in: unset (the
/// default) or 0 trims nothing, as before. It frees about 270 MB of resident
/// memory per session (tree 621 -> 350 MB in a 4 processor VM) and costs
/// about 3 ms on a creation served by a trimmed spare (27 -> 30 ms p50).
pub fn trim_after() -> Option<Duration> {
    static V: OnceLock<Option<Duration>> = OnceLock::new();
    *V.get_or_init(|| ms_opt_in(std::env::var("PSMUX_WARM_TRIM_MS").ok().as_deref()))
}

/// Whether a claimed, still booting shell goes to the pane class now: its
/// prompt is on screen, or it has had its time.
pub fn raise_due(shows_text: bool, now: Instant, deadline: Instant) -> bool {
    shows_text || now >= deadline
}

struct PendingRaise {
    pid: u32,
    term: Arc<Mutex<vt100::Parser>>,
    data_version: Arc<AtomicU64>,
    last_dv: u64,
    deadline: Instant,
}

fn pending() -> &'static Mutex<Vec<PendingRaise>> {
    static S: OnceLock<Mutex<Vec<PendingRaise>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}

/// How many entries [`pending`] holds, so the server loop's [`tick`] is one
/// atomic load while there is nothing to do.
static PENDING_COUNT: AtomicUsize = AtomicUsize::new(0);

/// A spare was claimed before its shell finished booting. Returns true when
/// the caller should raise it to the pane class NOW: it is the only claimed
/// shell still on its way to a prompt, the one the user is waiting on.
/// Otherwise it keeps the speculative class until its prompt shows, or
/// `deadline`, and [`tick`] raises it.
///
/// Measured (4 vCPU VM, psmux commands, 10 runs, calm / loaded): with every
/// claimed booting spare kept below normal the prompt p90 of a settled pool
/// was 956 / 1818 ms (the normal class surge: 400 / 555); raising the first
/// one gives 464 / 652 and eight commands back to back still take 385 /
/// 839 ms (1611 / 3728 with the normal class surge); raising every one at
/// its claim gives 437 / 643 but 944 / 1856 ms for the eight commands,
/// because each raised shell is three or four normal class threads again.
pub fn raise_when_booted(pid: u32, term: Arc<Mutex<vt100::Parser>>, data_version: Arc<AtomicU64>, deadline: Instant) -> bool {
    let mut now = false;
    if let Ok(mut p) = pending().lock() {
        now = raise_first(p.len());
        // Before the first output is read: the first tick looks at the screen.
        // A shell raised now stays listed until its prompt, so the next
        // claim knows one is still booting at the pane class.
        p.push(PendingRaise { pid, term, data_version, last_dv: u64::MAX, deadline });
        PENDING_COUNT.store(p.len(), Ordering::Relaxed);
    }
    now
}

/// Whether a spare claimed while booting is raised at its claim: when no
/// other claimed shell is still booting.
pub fn raise_first(claimed_still_booting: usize) -> bool {
    claimed_still_booting == 0
}

/// Called once per server loop iteration.
pub fn tick(now: Instant) {
    if PENDING_COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    let mut raise = Vec::new();
    if let Ok(mut p) = pending().lock() {
        p.retain_mut(|r| {
            let dv = r.data_version.load(Ordering::Relaxed);
            let mut shows = false;
            if dv != r.last_dv {
                r.last_dv = dv;
                shows = crate::types::screen_has_text(&r.term);
            }
            if raise_due(shows, now, r.deadline) {
                raise.push((r.pid, shows));
                false
            } else {
                true
            }
        });
        PENDING_COUNT.store(p.len(), Ordering::Relaxed);
    }
    for (pid, shows) in raise {
        crate::warm_trace!("claim: raised pid={} ({})", pid, if shows { "prompt" } else { "deadline" });
        // A no op for the one raised at its claim.
        crate::platform::foreground_shell_tree(pid);
    }
}

/// Hand a shell's working set back to the system. The pages stay on the
/// standby list, so whatever the shell touches again is a soft fault.
pub fn trim_now(pid: u32) -> bool {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
            fn CloseHandle(h: isize) -> i32;
            fn K32EmptyWorkingSet(h: *mut std::ffi::c_void) -> i32;
        }
        const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
        const PROCESS_SET_QUOTA: u32 = 0x0100;
        let ok = unsafe {
            let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA, 0, pid);
            if h == 0 {
                false
            } else {
                let ok = K32EmptyWorkingSet(h as *mut std::ffi::c_void) != 0;
                CloseHandle(h);
                ok
            }
        };
        crate::warm_trace!("pool: trimmed working set pid={} ok={}", pid, ok);
        ok
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        false
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_r27_perf_spare_boot.rs"]
mod tests_r27_perf_spare_boot;
