use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

use crate::types::{AppState, Pane, Node, LayoutKind, Window};
use crate::tree::{active_pane_mut, kill_leaf};
use crate::format::hostname_cached;

/// Sentinel value for cursor_shape: means "no DECSCUSR received from child yet".
/// When ConPTY passthrough mode is unavailable, DECSCUSR sequences from child
/// processes are consumed by ConPTY and never forwarded.  Using this sentinel
/// lets the rendering code skip emitting any cursor-shape override, so the
/// real terminal keeps its user-configured default cursor.
pub const CURSOR_SHAPE_UNSET: u8 = 255;

/// Originally sent a preemptive cursor-position report (\x1b[1;1R) to the
/// ConPTY input pipe at spawn time.  Disabled in issue #313: the ConPTY is
/// created with `PSEUDOCONSOLE_WIN32_INPUT_MODE` which expects input sequences
/// ending with `_`, not `R`.  The raw VT response confused the Win32 input
/// parser, leaving it in a half-state that consumed the first user keystroke
/// and triggered a PSReadLine bell on every freshly-attached pane.
///
/// CPR queries from ConPTY (ESC\[6n) are now handled reactively by
/// `scan_cpr_query` + `drain_cpr_pending`, which respond with the correct
/// cursor position on demand.
pub fn conpty_preemptive_dsr_response(_writer: &mut dyn std::io::Write) {
    // no-op: reactive CPR responder handles all ESC[6n queries (#313)
}

/// Non-blocking pane writer: queues bytes to a dedicated flush thread.
///
/// The ConPTY input pipe has a fixed 64KB buffer. A pane child that stops
/// reading stdin (e.g. a TUI busy with a long redraw) makes a direct
/// `write_all` on the server thread block, wedging every session on the
/// server. tmux never has this problem because pty writes go through a
/// libevent bufferevent that buffers in memory and flushes asynchronously;
/// this queue mirrors that contract: writes always complete immediately,
/// bytes are delivered in order, and backpressure is absorbed by memory
/// exactly like tmux's event buffer.
struct QueuedPaneWriter {
    tx: std::sync::mpsc::Sender<PaneInput>,
    pipe_bytes: Arc<std::sync::atomic::AtomicUsize>,
    failed: Arc<AtomicBool>,
    /// Set when the pane drops its writer.  Whatever is still queued then
    /// (the rest of a large paste into a pane being killed or respawned) is
    /// discarded instead of being written to a pane that no longer exists,
    /// the way tmux frees a closing pane's bufferevent with its pending output.
    closed: Arc<AtomicBool>,
}

impl Drop for QueuedPaneWriter {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
    }
}

impl std::io::Write for QueuedPaneWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.tx.send(PaneInput::Bytes(buf.to_vec())).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pane writer thread exited")
        })?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl PaneInputSink for QueuedPaneWriter {
    fn resize_prime_hook(&self) -> Option<Box<dyn FnMut() + Send>> {
        let tx = self.tx.clone();
        let closed = self.closed.clone();
        Some(Box::new(move || {
            if !closed.load(Ordering::Acquire) {
                let _ = tx.send(PaneInput::ResizePrime);
            }
        }))
    }

    fn queue_inject_paste(&mut self, job: InjectPaste) -> Result<(), InjectPaste> {
        self.tx.send(PaneInput::InjectPaste(job)).map_err(|e| match e.0 {
            PaneInput::InjectPaste(job) => job,
            _ => unreachable!("sent an InjectPaste"),
        })
    }

    fn try_queue_pipe(&mut self, bytes: Vec<u8>) -> Result<(), std::sync::mpsc::TrySendError<Vec<u8>>> {
        use std::sync::mpsc::TrySendError::{Disconnected, Full};
        if self.failed.load(Ordering::Acquire) || self.closed.load(Ordering::Acquire) {
            return Err(Disconnected(bytes));
        }
        let len = bytes.len();
        if len == 0 { return Ok(()); }
        // fetch_update, not try_update: same semantics, and try_update is a
        // recent stabilization that older toolchains building psmux lack.
        if self.pipe_bytes.fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
            (len <= PIPE_INPUT_BUDGET.saturating_sub(used)).then_some(used + len)
        }).is_err() {
            return Err(Full(bytes));
        }
        let permit = PipeInputPermit { bytes: len, used: self.pipe_bytes.clone() };
        self.tx.send(PaneInput::PipeBytes(bytes, permit)).map_err(|e| match e.0 {
            PaneInput::PipeBytes(bytes, _) => Disconnected(bytes),
            _ => unreachable!("sent PipeBytes"),
        })
    }
}

pub(crate) const PIPE_INPUT_BUDGET: usize = 64 * 1024;

/// Held through the actual PTY write, not just until the queue is drained.
pub(crate) struct PipeInputPermit {
    bytes: usize,
    used: Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for PipeInputPermit {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

/// One item on a pane's input queue.  The pane writer thread is the only
/// thing that delivers input to the pane child, so whatever reaches the child
/// reaches it in the order the server queued it, whichever channel carries it.
pub(crate) enum PaneInput {
    /// Bytes for the ConPTY input pipe.
    Bytes(Vec<u8>),
    PipeBytes(Vec<u8>, PipeInputPermit),
    /// A bracketed paste to deliver as console `KEY_EVENT` records
    /// (`WriteConsoleInputW`), the route `input::choose_paste_route` picks
    /// where conhost strips the paste markers from the pipe (issue #684).
    InjectPaste(InjectPaste),
    /// A Cygwin runtime pane was resized here: the writer thread writes
    /// [`portable_pty::win::conpty::CYGWIN_RESIZE_PRIME`] right before the
    /// next input queued after this mark (see [`wire_resize_prime`]).
    ResizePrime,
}

/// A bracketed paste waiting on a pane's queue to be injected into the pane
/// child's console input.  The payload the child receives is
/// `ESC[200~`, `text` with every CRLF / LF made CR, `ESC[201~`.
pub struct InjectPaste {
    /// The pane child the console belongs to, taken when the paste was
    /// queued.  A respawned pane has a new writer and a new queue, so this
    /// can never reach the new child.
    pub pid: u32,
    /// The paste text, held once (no second copy is made to deliver it).
    pub text: String,
    /// What a pipe fallback does with line endings, as for the pipe route
    /// (`input::write_paste_bytes`).
    pub normalize: bool,
}

/// What a pane's writer is: a byte sink for the input pipe that may also carry
/// a paste to be injected in order with those bytes.
///
/// Every pane writer psmux makes is a [`spawn_pane_write_queue`] queue, which
/// accepts the paste.  The default refuses it, so a writer that cannot keep
/// the paste in order with its bytes (a test stand in) hands the job back and
/// the caller writes the paste to the pipe instead.
pub trait PaneInputSink: std::io::Write + Send {
    /// Autonomous pipe input alone has a budget. A full queue returns ownership
    /// so the caller can pause its source without losing bytes.
    fn try_queue_pipe(&mut self, bytes: Vec<u8>) -> Result<(), std::sync::mpsc::TrySendError<Vec<u8>>> {
        Err(std::sync::mpsc::TrySendError::Disconnected(bytes))
    }

    /// Queue `job` behind everything already written.  Returns it when this
    /// writer cannot carry it (or its thread is gone).
    fn queue_inject_paste(&mut self, job: InjectPaste) -> Result<(), InjectPaste> {
        Err(job)
    }

    /// A hook that has the Cygwin resize prime written right before the next
    /// input this pane gets (see [`wire_resize_prime`]).  `None` when this
    /// writer has no queue to keep it in order.
    fn resize_prime_hook(&self) -> Option<Box<dyn FnMut() + Send>> {
        None
    }
}

/// Hand `master` a hook that, after every resize that changes the size, has
/// [`portable_pty::win::conpty::CYGWIN_RESIZE_PRIME`] written right before
/// the next input `writer` delivers.  The master keeps it only when the pane
/// child runs on the Cygwin console runtime (Git bash, MSYS2, Cygwin), which
/// loses the first input record after a resize; other panes never see the
/// prime.
///
/// The hook queues a mark ([`PaneInput::ResizePrime`]) on the pane's own
/// input queue: resizes and every write that queues pane input run on the
/// server thread, so the mark sits after whatever was queued before the
/// resize (a whole paste, a whole key sequence) and before anything queued
/// after it.  The pane writer thread, the one thread that writes the pipe,
/// passes the mark and writes the prime, in a write of its own, right before
/// the next input it delivers; never inside a paste or a key sequence.
/// Written at the resize instead, it could be read before the
/// runtime took the size change in, and the key typed later was then the
/// record lost (see the table at `CYGWIN_RESIZE_PRIME`): through psmux,
/// test_gitbash_split_first_key lost the first key after 5 of 100 splits on
/// Windows 11 26300 that way, and 0 of 100 with the prime held back.  No
/// input, no prime.
pub(crate) fn wire_resize_prime(master: &dyn portable_pty::MasterPty, writer: &dyn PaneInputSink) {
    if let Some(hook) = writer.resize_prime_hook() {
        let _ = master.set_resize_hook(hook);
    }
}

/// A pane fixture's writer that drops everything (`util::stub_pane_pty`).
impl PaneInputSink for std::io::Sink {}

/// How an injected paste ended, as the pane writer thread sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasteInjectResult {
    /// Bytes of the logical payload (`ESC[200~` + text + `ESC[201~`, before
    /// line ending normalisation) the child's console has taken.  Always on a
    /// character boundary, and never between the CR and LF of a CRLF.
    pub consumed: usize,
    /// True when the whole payload was taken.
    pub complete: bool,
}

/// Delivers an [`InjectPaste`] for the pane writer thread: `(pid, text, abort)`.
/// `abort` turns true when the pane drops its writer; the injector stops at its
/// next chunk.  The real one is `platform::mouse_inject::inject_paste`.
pub(crate) type PasteInjector =
    Arc<dyn Fn(u32, &str, &AtomicBool) -> PasteInjectResult + Send + Sync>;

/// Records per `WriteConsoleInputW` call when injecting a paste, and the pause
/// after each full chunk (both unchanged from the synchronous injection this
/// replaces, so a 19045 child sees the same pacing; the pause now holds only
/// this pane's queue, never the server or the console lock).
pub(crate) const INJECT_CHUNK: usize = 2048;
pub(crate) const INJECT_PAUSE: Duration = Duration::from_millis(5);

const PASTE_OPEN: &str = "\x1b[200~";
const PASTE_CLOSE: &str = "\x1b[201~";

/// The UTF-16 units an injected paste is made of, each with the payload byte
/// offset reached once it has been delivered.  CRLF and bare LF become one CR
/// (what the console input buffer means by a line break); the CR of a CRLF
/// carries the offset past its LF, so a fallback never restarts on that LF.
pub(crate) fn paste_inject_units(text: &str) -> PasteInjectUnits<'_> {
    PasteInjectUnits { text, part: 0, pos: 0, pending: None }
}

/// Iterator behind [`paste_inject_units`].
pub(crate) struct PasteInjectUnits<'a> {
    text: &'a str,
    /// 0 the open marker, 1 the text, 2 the close marker, 3 done.
    part: u8,
    /// Byte position inside the current part.
    pos: usize,
    /// Second half of a surrogate pair.
    pending: Option<(u16, usize)>,
}

impl Iterator for PasteInjectUnits<'_> {
    type Item = (u16, usize);
    fn next(&mut self) -> Option<(u16, usize)> {
        if let Some(p) = self.pending.take() {
            return Some(p);
        }
        loop {
            let (s, base) = match self.part {
                0 => (PASTE_OPEN, 0),
                1 => (self.text, PASTE_OPEN.len()),
                2 => (PASTE_CLOSE, PASTE_OPEN.len() + self.text.len()),
                _ => return None,
            };
            let Some(c) = s[self.pos..].chars().next() else {
                self.part += 1;
                self.pos = 0;
                continue;
            };
            let start = base + self.pos;
            self.pos += c.len_utf8();
            let mut end = base + self.pos;
            let mut c = c;
            if self.part == 1 {
                if c == '\r' && s.as_bytes().get(self.pos) == Some(&b'\n') {
                    // CRLF: one CR, and the LF goes with it.
                    self.pos += 1;
                    end += 1;
                } else if c == '\n' {
                    c = '\r';
                }
            }
            let mut buf = [0u16; 2];
            let units = c.encode_utf16(&mut buf);
            if units.len() == 2 {
                // Only the second half of a surrogate pair completes the character.
                self.pending = Some((units[1], end));
                return Some((units[0], start));
            }
            return Some((units[0], end));
        }
    }
}

/// Inject a paste in chunks of [`INJECT_CHUNK`] UTF-16 units through `write`,
/// which returns how many units the console took (`None` on failure).
///
/// Streams: the payload is never expanded into a full size record array, so
/// injecting holds one chunk on top of the text already on the queue.  A
/// short write resumes with the units not taken, a write that takes nothing
/// is retried once after 10 ms, and `abort` is checked before every chunk.
pub(crate) fn drive_paste_inject(
    text: &str,
    abort: &AtomicBool,
    pause: Duration,
    mut write: impl FnMut(&[u16]) -> Option<usize>,
) -> PasteInjectResult {
    let total = PASTE_OPEN.len() + text.len() + PASTE_CLOSE.len();
    let mut units = paste_inject_units(text);
    let mut chunk: Vec<u16> = Vec::with_capacity(INJECT_CHUNK);
    let mut ends: Vec<usize> = Vec::with_capacity(INJECT_CHUNK);
    let mut consumed = 0usize;
    let mut exhausted = false;
    loop {
        while !exhausted && chunk.len() < INJECT_CHUNK {
            match units.next() {
                Some((u, end)) => { chunk.push(u); ends.push(end); }
                None => exhausted = true,
            }
        }
        if chunk.is_empty() {
            return PasteInjectResult { consumed: total, complete: true };
        }
        if abort.load(Ordering::Acquire) {
            return PasteInjectResult { consumed, complete: false };
        }
        let full = chunk.len() >= INJECT_CHUNK;
        let mut n = write(&chunk).unwrap_or(0).min(chunk.len());
        if n == 0 {
            std::thread::sleep(Duration::from_millis(10));
            n = write(&chunk).unwrap_or(0).min(chunk.len());
            if n == 0 {
                return PasteInjectResult { consumed, complete: false };
            }
        }
        consumed = ends[n - 1];
        chunk.drain(..n);
        ends.drain(..n);
        if full && !(exhausted && chunk.is_empty()) && !pause.is_zero() {
            std::thread::sleep(pause);
        }
    }
}

/// The real injector: the pane child's console, through `WriteConsoleInputW`.
fn console_paste_injector() -> PasteInjector {
    Arc::new(|pid, text, abort| crate::platform::mouse_inject::inject_paste(pid, text, abort))
}

/// Largest single write the pane writer thread builds by coalescing queued
/// buffers.  One buffer larger than this is still written whole.
pub(crate) const WRITE_COALESCE_MAX: usize = 64 * 1024;

/// Wrap a raw PTY writer in a queue drained by a dedicated thread.
///
/// The inner writer's lifetime must match the pane's: dropping the ConPTY
/// master writer closes the child's input pipe, which a shell reads as EOF
/// and exits on — closing the whole window. A transient write error (e.g.
/// while a TUI child is tearing down) must therefore NOT end the thread;
/// it only stops further writes. The thread — and with it the inner
/// writer — goes away only when the queue side is dropped with the pane.
pub fn spawn_pane_write_queue(
    inner: Box<dyn std::io::Write + Send>,
) -> Box<dyn PaneInputSink> {
    spawn_pane_write_queue_with(inner, console_paste_injector())
}

/// [`spawn_pane_write_queue`] with the paste injector supplied, so the queue
/// can be driven by a stand in for the console in tests.
///
/// An [`InjectPaste`] is delivered by THIS thread when it reaches the item,
/// so the keys queued before a paste reach the child before it, the keys
/// queued after it arrive after `ESC[201~`, and the server thread never waits
/// for an injection (issue #684's route used to run the whole
/// `WriteConsoleInputW` sequence on the server thread: 3.8 s of total server
/// freeze for a 1.3 MB paste).  A failed injection falls back to the pipe
/// HERE, in place, for exactly the part the console did not take, so the
/// fallback keeps the same position in the queue and nothing is duplicated.
pub(crate) fn spawn_pane_write_queue_with(
    mut inner: Box<dyn std::io::Write + Send>,
    injector: PasteInjector,
) -> Box<dyn PaneInputSink> {
    let (tx, rx) = std::sync::mpsc::channel::<PaneInput>();
    let closed = Arc::new(AtomicBool::new(false));
    let closed_rx = closed.clone();
    let pipe_bytes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let failed = Arc::new(AtomicBool::new(false));
    let failed_rx = failed.clone();
    let _ = std::thread::Builder::new()
        .name("pane-writer".to_string())
        .spawn(move || {
            let mut broken = false;
            // A ResizePrime mark was passed and no input has followed it yet.
            let mut prime_pending = false;
            // An item taken while coalescing that is not bytes: it is next.
            let mut next: Option<PaneInput> = None;
            loop {
                let item = match next.take() {
                    Some(item) => item,
                    None => match rx.recv() {
                        Ok(item) => item,
                        Err(_) => break,
                    },
                };
                match item {
                    PaneInput::Bytes(mut buf) => {
                        // Coalesce whatever else is already queued into one
                        // write, up to a cap: a large paste is queued in
                        // 64 KiB slices (input::PASTE_SLICE) and gluing all
                        // of them back together here would make a second
                        // full size copy of it.  Coalescing stops at a paste
                        // to inject, which must follow these bytes.
                        while buf.len() < WRITE_COALESCE_MAX {
                            match rx.try_recv() {
                                Ok(PaneInput::Bytes(more)) => buf.extend_from_slice(&more),
                                Ok(other) => { next = Some(other); break; }
                                Err(_) => break,
                            }
                        }
                        if broken || closed_rx.load(Ordering::Acquire) {
                            continue;
                        }
                        write_pending_resize_prime(&mut *inner, &mut prime_pending);
                        if inner.write_all(&buf).is_err() {
                            broken = true;
                            failed_rx.store(true, Ordering::Release);
                            continue;
                        }
                        let _ = inner.flush();
                        crate::pty_trace::mark("w", 0, &buf);
                    }
                    PaneInput::PipeBytes(buf, _permit) => {
                        if broken || closed_rx.load(Ordering::Acquire) {
                            continue;
                        }
                        write_pending_resize_prime(&mut *inner, &mut prime_pending);
                        if inner.write_all(&buf).is_err() {
                            broken = true;
                            failed_rx.store(true, Ordering::Release);
                            continue;
                        }
                        let _ = inner.flush();
                        crate::pty_trace::mark("w", 0, &buf);
                    }
                    PaneInput::InjectPaste(job) => {
                        if closed_rx.load(Ordering::Acquire) {
                            continue;
                        }
                        // The prime goes down the pipe and the paste into the
                        // console input directly, so the two are not ordered
                        // against each other.  Injection is the route only
                        // below build 22523 (input::choose_paste_route) and
                        // the prime is sent only from 22000, so this meets
                        // 22000 to 22522 alone.
                        if !broken {
                            write_pending_resize_prime(&mut *inner, &mut prime_pending);
                        }
                        let r = injector(job.pid, &job.text, &closed_rx);
                        crate::debug_log::input_log(
                            "paste",
                            &format!(
                                "route=inject pid={} text_len={} ok={}",
                                job.pid, job.text.len(), r.complete
                            ),
                        );
                        if r.complete || closed_rx.load(Ordering::Acquire) {
                            continue;
                        }
                        crate::debug_log::input_log(
                            "paste",
                            &format!(
                                "route=inject failed, falling back to the pipe (the console took {} of {} payload bytes)",
                                r.consumed, job.text.len() + 12
                            ),
                        );
                        if broken {
                            continue;
                        }
                        if !crate::input::write_paste_remainder(&mut *inner, &job.text, r.consumed, job.normalize) {
                            broken = true;
                            failed_rx.store(true, Ordering::Release);
                        }
                    }
                    PaneInput::ResizePrime => prime_pending = true,
                }
            }
        });
    Box::new(QueuedPaneWriter { tx, closed, pipe_bytes, failed })
}

/// Write [`portable_pty::win::conpty::CYGWIN_RESIZE_PRIME`] to `inner` when
/// a [`PaneInput::ResizePrime`] mark was passed since the last input, so it
/// lands right before the input about to be written.
fn write_pending_resize_prime(inner: &mut dyn std::io::Write, pending: &mut bool) {
    if !std::mem::take(pending) {
        return;
    }
    let prime = portable_pty::win::conpty::CYGWIN_RESIZE_PRIME;
    if inner.write_all(prime).is_ok() {
        let _ = inner.flush();
        crate::pty_trace::mark("w", 0, prime);
    }
}

/// Cached resolved shell path to avoid repeated `which::which()` PATH scans.
/// Resolved once on first use, reused for all subsequent pane spawns.
static CACHED_SHELL_PATH: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// Swap an MSIX package-interior executable path for its app execution alias.
///
/// Store/MSIX packages (e.g. PowerShell installed from the Microsoft Store)
/// put their package-interior directory (`C:\Program Files\WindowsApps\<pkg>`)
/// on PATH, so `which` resolves `pwsh` to the exe INSIDE the package.
/// Launching that exe directly is unsupported: the MSIX activation that
/// CreateProcessW performs for a package-identity exe depends on the calling
/// process's environment, and under ConPTY with a redirected `USERPROFILE`
/// (test isolation, roaming setups) it fails with ACCESS_DENIED, so the pane
/// child never spawns.  The supported launch surface is the app execution
/// alias under `%LOCALAPPDATA%\Microsoft\WindowsApps`, which the loader
/// resolves in-kernel regardless of environment.  `which` cannot return the
/// alias itself: it is a zero-length APPEXECLINK reparse point that normal
/// metadata traversal cannot follow, so `which` skips it as invalid — hence
/// this post-resolution swap (probed with `symlink_metadata`, which does not
/// follow the reparse point).
#[cfg(windows)]
pub fn prefer_app_execution_alias(resolved: String) -> String {
    let lower = resolved.to_ascii_lowercase();
    // Package interior lives under `...\WindowsApps\<pkg>\...`; the alias dir
    // is `...\Microsoft\WindowsApps\` — only rewrite the former.
    if !lower.contains("\\windowsapps\\") || lower.contains("\\microsoft\\windowsapps\\") {
        return resolved;
    }
    let Some(file_name) = std::path::Path::new(&resolved).file_name() else {
        return resolved;
    };
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let alias = std::path::Path::new(&local)
            .join("Microsoft")
            .join("WindowsApps")
            .join(file_name);
        if std::fs::symlink_metadata(&alias).is_ok() {
            return alias.to_string_lossy().into_owned();
        }
    }
    resolved
}

#[cfg(not(windows))]
pub fn prefer_app_execution_alias(resolved: String) -> String {
    resolved
}

/// Get the cached shell path, resolving via `which` only on first call.
///
/// MSIX/Store-packaged executables (anywhere under `\WindowsApps\`, whether
/// the app-execution alias or the package-interior exe) cannot be activated
/// from a non-interactive SSH-spawned process: confirmed by a bare
/// `CreateProcessW` of the alias failing with ACCESS_DENIED under sshd with
/// no psmux code involved at all -- Windows' AppModel/MSIX activation
/// requires a proper interactive user session, which sshd's non-interactive
/// command execution does not provide. When this server process was itself
/// spawned from an SSH command (`SSH_CONNECTION`/`SSH_CLIENT` inherited from
/// sshd), skip a WindowsApps-hosted shell and fall back to the classic
/// (non-MSIX) `powershell.exe`, which every Windows install ships outside
/// the package store and which activates fine in any process context. This
/// turns a hard "psmux: failed to create session" for Store-only-pwsh users
/// attaching over SSH into a graceful degrade instead (issue #167 class).
///
/// The SSH markers alone are not enough (#924): a server started in session
/// 0 without them (a service, a scheduled task, an SSH command whose
/// environment was scrubbed) hits the same ACCESS_DENIED on every pane.
/// Windows OpenSSH runs every session in session 0, so "this process runs in
/// session 0" is the condition that actually matters; it is one syscall,
/// taken once per process inside this cache, so the normal path spawns no
/// probe process.
pub fn cached_shell() -> Option<&'static str> {
    CACHED_SHELL_PATH.get_or_init(|| {
        let store_unusable = store_shell_unusable;
        let which_path = |name: &str| {
            which::which(name).ok().map(|p| p.to_string_lossy().into_owned())
        };
        let walk = which_path("pwsh")
            .or_else(|| which_path("powershell"))
            .or_else(|| which_path("cmd"))
            .map(prefer_app_execution_alias);
        select_default_shell(
            shell_from_env(),
            walk,
            store_unusable,
            || which_path("powershell"),
            || which_path("cmd"),
        )
    }).as_deref()
}

/// Can this process NOT start a Store (MSIX) packaged program? True under an
/// SSH command or in session 0, where MSIX activation fails with
/// ACCESS_DENIED (see [`cached_shell`]). Shared by everything that picks a
/// shell, so a pane and a `run-shell` never disagree about it.
pub fn store_shell_unusable() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some()
        || std::env::var_os("SSH_CLIENT").is_some()
        || in_session_zero()
}

/// Is this path an MSIX/Store packaged executable (app execution alias or
/// package interior)? Both live under a `\WindowsApps\` directory.
pub fn is_store_shell_path(path: &str) -> bool {
    path.to_ascii_lowercase().contains("\\windowsapps\\")
}

/// Pick the default shell from its candidates, as `cached_shell` does, with
/// every environment probe passed in so the rule is unit testable (#924).
///
/// tmux seeds `default-shell` from $SHELL first (tmux.c getshell()), and
/// keeps it only when checkshell() says it can be executed; otherwise it
/// falls back (spawn.c uses `_PATH_BSHELL` when checkshell fails). The
/// Windows reading: a Store packaged shell cannot be executed when
/// `store_unusable()` is true, so neither an explicit SHELL nor the
/// pwsh > powershell > cmd walk may pick one then; the fallback is classic
/// Windows PowerShell, then cmd.exe, neither of which is ever MSIX packaged.
/// `store_unusable` and the fallbacks are only evaluated when a Store path
/// was actually chosen, so the normal path costs nothing extra.
pub fn select_default_shell(
    from_env: Option<String>,
    walk: Option<String>,
    store_unusable: impl FnOnce() -> bool,
    classic_powershell: impl FnOnce() -> Option<String>,
    cmd: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let chosen = from_env.or(walk)?;
    if !is_store_shell_path(&chosen) || !store_unusable() {
        return Some(chosen);
    }
    if let Some(classic) = classic_powershell().filter(|p| !is_store_shell_path(p)) {
        return Some(classic);
    }
    if let Some(cmd) = cmd() {
        return Some(cmd);
    }
    // Nothing better exists; let the spawn report the real error.
    Some(chosen)
}

/// Does this process run in session 0 (services, Windows OpenSSH)? MSIX app
/// activation needs an interactive session, which session 0 never is.
#[cfg(windows)]
fn in_session_zero() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn ProcessIdToSessionId(dw_process_id: u32, p_session_id: *mut u32) -> i32;
    }
    let mut session_id: u32 = u32::MAX;
    // SAFETY: plain out parameter for our own pid.
    let ok = unsafe { ProcessIdToSessionId(std::process::id(), &mut session_id) };
    ok != 0 && session_id == 0
}

#[cfg(not(windows))]
fn in_session_zero() -> bool {
    false
}

/// The shell named by the SHELL environment variable, if it is one psmux can
/// actually spawn (#683).
///
/// tmux's `checkshell()` (tmux.c) accepts $SHELL only when it is an absolute
/// path, executable, and not tmux itself (`areshell()`). The Windows reading of
/// that rule: an absolute path must exist and carry an executable extension; a
/// bare name (`powershell`, `nu`, `wsl`) is resolved on PATH the same way the
/// `default-shell` option already accepts one; anything else, and in particular
/// the POSIX style `/usr/bin/bash` Git Bash exports, is not a Windows shell and
/// is ignored so the pwsh > powershell > cmd walk stays in charge.
pub fn shell_from_env() -> Option<String> {
    shell_from_env_value(std::env::var("SHELL").ok()?.as_str())
}

/// `shell_from_env` over an explicit value, so the rule is unit testable
/// without touching the process environment.
pub fn shell_from_env_value(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    let path = std::path::Path::new(value);
    let resolved = if path.is_absolute() {
        if !path.is_file() {
            return None;
        }
        value.to_string()
    } else if value.contains(['/', '\\']) {
        // `/usr/bin/bash`, `./sh`, `bin\sh.exe`: not an absolute Windows path.
        return None;
    } else {
        which::which(value).ok()?.to_string_lossy().into_owned()
    };
    let resolved_path = std::path::Path::new(&resolved);
    let ext = resolved_path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    // CreateProcess can start these directly; a `.ps1` or an extensionless
    // file cannot be a shell here, just as a non executable fails X_OK.
    if !matches!(ext.as_str(), "exe" | "com" | "bat" | "cmd") {
        return None;
    }
    // areshell(): tmux refuses to use itself as the shell.
    let stem = resolved_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(stem.as_str(), "psmux" | "tmux" | "pmux") {
        return None;
    }
    Some(prefer_app_execution_alias(resolved))
}

/// Strip the explicit-argv marker from a command string for naming purposes.
///
/// `new-window -- prog args...` reaches here as `"-- prog args..."`: the
/// server keeps the `--` marker so `build_command` knows to exec the argv
/// directly (#582).  Naming code must skip the marker, or the window ends up
/// called `--` instead of the program (`build_command` decodes it, this used
/// not to).  `--` with no tail means "just the default shell", so `None`.
fn command_text_for_naming(cmd: &str) -> Option<&str> {
    let trimmed = cmd.trim_start();
    match trimmed.strip_prefix("--") {
        Some(rest) if rest.is_empty() => None,
        Some(rest) if rest.starts_with(char::is_whitespace) => {
            let tail = rest.trim();
            if tail.is_empty() { None } else { Some(tail) }
        }
        // e.g. "--foo": not the argv marker, an ordinary command string.
        _ => Some(cmd),
    }
}

/// Quote one command word the way tmux's `args_escape` (arguments.c) picks
/// quotes, so `#{pane_start_command}` reads like tmux's: a word carrying a
/// space or a shell metacharacter comes back quoted, a plain one bare.
///
/// tmux also runs the word through `utf8_stravis(VIS_OCTAL|VIS_CSTYLE|...)`,
/// which turns every `\` into `\\`. That is deliberate on Unix and actively
/// wrong here — a Windows command is full of literal backslashes
/// (`C:\tools\hud.ps1`), and doubling them would corrupt the very string a
/// tool matches on. So psmux keeps the quote SELECTION and drops the
/// backslash escaping.
fn quote_start_command_word(word: &str) -> String {
    // tmux: `static const char dquoted[] = " #';${}%";` then
    // `static const char squoted[] = " \"";`
    const DQUOTED: &[char] = &[' ', '\t', '#', '\'', ';', '$', '{', '}', '%'];
    const SQUOTED: &[char] = &[' ', '\t', '"'];
    if word.is_empty() {
        return "''".to_string();
    }
    if word.contains(DQUOTED) {
        format!("\"{}\"", word)
    } else if word.contains(SQUOTED) {
        format!("'{}'", word)
    } else {
        word.to_string()
    }
}

/// What to STORE in `Pane::start_command` for a pane about to be spawned with
/// `command` (issue #580).
///
/// tmux stores the spawn argv on the pane (`window_pane.argc/argv`) and
/// stringifies it only on demand (format.c `format_cb_start_command` ->
/// `cmd_stringify_argv`); the stored copy is the one a later bare respawn
/// re-executes. psmux mirrors that by storing the operand VERBATIM, exactly as
/// `build_command` would receive it (the `-- prog args` argv form keeps its
/// `--` marker), so the value round-trips back through `build_command` on a
/// respawn. Rendering for `#{pane_start_command}` happens in
/// `start_command_display`.
///
/// It is captured BEFORE `build_command` rewrites anything, so none of psmux's
/// spawn machinery (the `cat` blocker substitution, the shell wrapper, the
/// warm pool's `powershell-pane.cmd`) can leak into the variable.
pub fn start_command_raw(command: Option<&str>) -> String {
    let Some(cmd) = command else { return String::new() };
    let trimmed = cmd.trim();
    if trimmed == "--" { String::new() } else { trimmed.to_string() }
}

/// `start_command_raw` for the raw-argv window path (`create_window_raw`),
/// where the tokens arrive already split. Stored in the `--` form so a later
/// respawn re-execs the same argv rather than re-parsing it as a shell string.
pub fn start_command_raw_argv(raw_args: &[String]) -> String {
    if raw_args.is_empty() {
        return String::new();
    }
    // The exact encoding, not the display quoting: a later respawn decodes
    // this with `decode_argv`, and the display form (`dq"x%` as `"dq"x%"`)
    // does not decode back to the same words (#794).
    encode_argv_form(raw_args)
}

/// Quote argv words so [`decode_argv`] gives back exactly the same words: the
/// tail of the `-- prog args` argv form that carries an explicit argument
/// vector between the CLI, the server and `build_command` (#582, #794).
///
/// An empty word is `''`, a word with a `'` goes in double quotes with `\` and
/// `"` escaped, a word with whitespace or `"` in single quotes (literal), and
/// anything else bare. A bare `;` or `\;` stays bare: it is data here, and the
/// chained command splitter has already run.
pub fn requote_argv<S: AsRef<str>>(words: &[S]) -> String {
    words.iter().map(|w| {
        let t = w.as_ref();
        if t.is_empty() {
            "''".to_string()
        } else if t == ";" || t == "\\;" {
            t.to_string()
        } else if t.contains('\'') {
            format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\""))
        } else if t.chars().any(|c| c.is_whitespace() || c == '"') {
            format!("'{}'", t)
        } else {
            t.to_string()
        }
    }).collect::<Vec<String>>().join(" ")
}

/// `-- <requoted words>`: the argv form of a pane command.
pub fn encode_argv_form<S: AsRef<str>>(words: &[S]) -> String {
    format!("-- {}", requote_argv(words))
}

/// The words of an argv form's tail, exactly as [`requote_argv`] wrote them.
/// It is the command parser's own tokenizer, which `requote_argv` was written
/// against; the spawn tokenizer that used to decode it knows no escapes, so a
/// word holding a quote and a backslash came back changed (#794).
pub fn decode_argv(tail: &str) -> Vec<String> {
    crate::commands::parse_command_line(tail)
}

/// Render a stored `Pane::start_command` for `#{pane_start_command}`.
///
/// tmux's `cmd_stringify_argv` returns `""` for an empty argv (so a
/// default-shell pane reports EMPTY, never the shell path) and otherwise joins
/// the escaped argv words. Matching that here:
///
/// * `""` (default shell, warm-pool claim included) -> `""`
/// * `-- prog args` -> `prog args` (the token list, already per-token quoted)
/// * any other string -> that string as ONE word, quoted if it needs it
pub fn start_command_display(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(rest) = trimmed.strip_prefix("--") {
        if rest.is_empty() {
            return String::new();
        }
        if rest.starts_with(char::is_whitespace) {
            // Each word as tmux's cmd_stringify_argv writes it, whichever
            // encoding carried the argv here.
            return decode_argv(rest)
                .iter()
                .map(|w| quote_start_command_word(w))
                .collect::<Vec<_>>()
                .join(" ");
        }
    }
    quote_start_command_word(trimmed)
}

/// Determine the default shell name for window naming (like tmux shows "bash", "zsh").
fn default_shell_name(command: Option<&str>, configured_shell: Option<&str>) -> String {
    let command = command.and_then(command_text_for_naming);
    if let Some(cmd) = command {
        // Extract the program name from the command string (space-aware)
        let (prog, _) = resolve_shell_program(cmd);
        std::path::Path::new(&prog)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(cmd)
            .to_string()
    } else if let Some(shell) = configured_shell {
        // Use configured default-shell name (space-aware)
        let (prog, _) = resolve_shell_program(shell);
        std::path::Path::new(&prog)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(shell)
            .to_string()
    } else {
        // Default shell — use cached resolved path
        cached_shell()
            .and_then(|p| std::path::Path::new(p).file_stem().map(|s| s.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "shell".into())
    }
}

/// Does this `default-shell`/`default-command` string need to be evaluated
/// fresh at consume time rather than transplanted from a pre-spawned warm
/// pane? True when it contains a format token (e.g. `#{pane_current_path}`):
/// that value depends on which pane is active *right now*, at the moment
/// new-window/split-window runs, so only a cold spawn's `expand_format` call
/// (which runs then, not at warm-pane pre-spawn time) can resolve it
/// correctly. A static command with no format tokens is fine to transplant —
/// `warm_pane_sync` already respawns the pool with that exact command on
/// change, so the pre-spawned process already matches what a cold spawn
/// would produce.
pub(crate) fn default_shell_needs_fresh_eval(default_shell: &str) -> bool {
    default_shell.contains("#{")
}

/// Command syntax a pane's shell understands for the injected rehome line.
///
/// The rehome is typed into an *already running* shell, so the snippet has to
/// parse in the language that shell speaks. Keying it on the host OS instead
/// of the shell is what broke Git Bash panes on Windows (#600): the PowerShell
/// form was typed into bash, which answered with
/// `bash: syntax error near unexpected token '('` and never changed directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RehomeSyntax {
    /// pwsh / powershell.
    PowerShell,
    /// bash, sh, zsh, fish, dash, ksh, csh and friends.
    Posix,
    /// Nushell (`nu` / `nushell`).
    Nu,
    /// cmd.exe.
    Cmd,
}

/// The lowercased file stem of one program path: `C:\Program Files\Git\bin\bash.exe`
/// and `bash` both reduce to `bash`.
fn program_stem(program: &str) -> String {
    std::path::Path::new(program)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase()
}

/// The rehome dialect a shell's basename implies, or `None` when psmux does
/// not know the shell. The names are the ones `docs/multi-shell.md` documents.
fn rehome_syntax_for_stem(stem: &str) -> Option<RehomeSyntax> {
    if POSIX_SHELL_STEMS.contains(&stem) || matches!(stem, "ash" | "busybox" | "git-bash") {
        // `git-bash` is Git Bash's GUI launcher; remap_git_bash_launcher
        // rewrites it to the console `bash.exe` beside it when that file is
        // there, and when it is not the launcher still names bash.
        Some(RehomeSyntax::Posix)
    } else if stem == "nu" || stem == "nushell" {
        Some(RehomeSyntax::Nu)
    } else if stem == "cmd" {
        Some(RehomeSyntax::Cmd)
    } else if stem == "pwsh" || stem == "powershell" {
        Some(RehomeSyntax::PowerShell)
    } else {
        None
    }
}

/// Read `value` as ONE program path and return its stem, for the case where
/// `resolve_shell_program` could not resolve it.
///
/// That resolver identifies the program by looking it up on disk and on PATH,
/// and only falls back to a quote-aware split when the lookup fails. So an
/// UNQUOTED absolute path containing spaces classifies correctly on a machine
/// where it exists and wrongly on one where it does not: the split turns
/// `C:\Program Files\Git\bin\bash.exe` into the program `C:\Program` plus two
/// arguments, and the dialect then comes from `Program` (#672). Which dialect
/// a pane's shell speaks cannot depend on the filesystem, so when the resolved
/// program names no shell psmux knows, the whole value is read as a single
/// path instead.
///
/// Only when nothing in the value looks like an argument: a real command line
/// such as `pwsh -File C:\x\bash.ps1` ends in a path of its own and must never
/// be read this way.
fn whole_value_program_stem(value: &str) -> Option<String> {
    if value.contains('"') {
        return None;
    }
    let mut tokens = value.split_whitespace();
    tokens.next()?;
    if tokens.any(|t| t.starts_with('-') || t.starts_with('/')) {
        return None;
    }
    Some(program_stem(value))
}

/// Pick the rehome syntax from the shell that is actually running in the pane.
///
/// `shell` is the configured `default-shell` (possibly a whole command line
/// with arguments, possibly empty). Empty means psmux spawned its own default
/// shell, which is pwsh/powershell on Windows and a POSIX shell elsewhere.
/// An unrecognised program keeps the platform default rather than guessing.
///
/// The decision is made on the program's BASENAME, so every spelling of one
/// shell agrees: bare name or absolute path, forward or backslashes, with or
/// without `.exe`, any letter case, quoted, and with arguments (#672).
pub(crate) fn rehome_syntax_for_shell(shell: &str) -> RehomeSyntax {
    let platform_default = if cfg!(windows) { RehomeSyntax::PowerShell } else { RehomeSyntax::Posix };
    let shell = shell.trim();
    if shell.is_empty() {
        return platform_default;
    }
    let (program, _) = resolve_shell_program(shell);
    let program = remap_git_bash_launcher(program);
    if let Some(syntax) = rehome_syntax_for_stem(&program_stem(&program)) {
        return syntax;
    }
    // The resolver named no shell psmux knows. Before falling back to the
    // platform default, read the value as one path: that is what an unquoted
    // Git Bash path does on a machine where it is not installed (#672).
    if let Some(stem) = whole_value_program_stem(shell) {
        if let Some(syntax) = rehome_syntax_for_stem(&stem) {
            return syntax;
        }
    }
    platform_default
}

/// Build the command injected to silently re-home a pane's shell to `dir`.
///
/// The trailing clear (`cls` for PowerShell and cmd, `clear` for POSIX shells)
/// wipes the visible echo and its CSI 2J is what ends the render squelch; the
/// trailing `\r` submits it as one command line. The leading space asks shells
/// that ignore space-prefixed commands to skip the history entry (best-effort,
/// not every shell honours it).
///
/// Quoting is per shell: PowerShell doubles an embedded single quote, POSIX
/// shells use the `'\''` idiom (a single-quoted string cannot contain an
/// escape), and cmd wraps in double quotes (a Windows path cannot contain one).
///
/// The PowerShell form also explicitly syncs the OS-level current directory via
/// `[System.IO.Directory]::SetCurrentDirectory`. PowerShell's `cd`/`Set-Location`
/// updates its own `$PWD` provider location but does NOT call Win32
/// `SetCurrentDirectory()`, so the process's PEB (which is what
/// `#{pane_current_path}` reads via a PEB walk) keeps reporting the
/// directory the shell was originally spawned in. Normally psmux's own
/// CWD_SYNC profile hook (`build_psrl_init`) papers over this by wrapping
/// `Set-Location`, but that hook is skipped whenever `-NoProfile` is in
/// effect (see `build_default_shell`). Embedding the sync directly in the
/// injected command keeps the rehome correct regardless of whether that
/// hook is installed. `cd` in a POSIX shell and `cd /d` in cmd both move the
/// process CWD themselves, so neither needs an equivalent.
pub(crate) fn rehome_command(dir: &str, syntax: RehomeSyntax) -> String {
    match syntax {
        RehomeSyntax::PowerShell => {
            let escaped = dir.replace('\'', "''");
            format!(
                " cd '{}'; try {{ [System.IO.Directory]::SetCurrentDirectory($PWD.ProviderPath) }} catch {{}}; cls\r",
                escaped
            )
        }
        RehomeSyntax::Posix => {
            // A Windows path reaches a POSIX shell (Git Bash, MSYS2, Cygwin)
            // with backslashes; forward slashes are accepted by the same
            // shells and leave nothing for the reader to misparse. Off
            // Windows a backslash is an ordinary filename character, so the
            // path is passed through untouched.
            let dir = if cfg!(windows) { dir.replace('\\', "/") } else { dir.to_string() };
            let escaped = dir.replace('\'', r"'\''");
            format!(" cd '{}'; clear\r", escaped)
        }
        RehomeSyntax::Nu => {
            // Nushell single quotes are fully literal and have NO escape for
            // a quote: doubling ('') keeps both characters, and a backslash
            // before a quote does nothing but close the string. A path with
            // an apostrophe therefore cannot travel in single quotes at all,
            // while Windows paths may legally contain one. Double quotes can
            // hold it, and there a backslash IS an escape (`"C:\Users"` is
            // a parse error, `\U` is not a known escape), so the backslash
            // and the double quote are escaped; `\$` is accepted too.
            //
            // The path keeps its own separators. Unlike bash, a backslash is
            // an ordinary character inside nu single quotes, and rewriting
            // it to `/` is not harmless here: nu keeps the spelling it was
            // given, so `\\server\share\dir` became `//server/share\dir` in
            // `$env.PWD`.
            if dir.contains('\'') {
                let escaped = dir.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$");
                format!(" cd \"{}\"; clear\r", escaped)
            } else {
                format!(" cd '{}'; clear\r", dir)
            }
        }
        RehomeSyntax::Cmd => {
            let escaped = dir.replace('"', "");
            format!(" cd /d \"{}\" & cls\r", escaped)
        }
    }
}

/// Silently re-home an already-running pane's shell to `dir`: inject
/// [`rehome_command`] and squelch the pane's rendering until the resulting
/// screen-clear (CSI 2J) fires or a 500ms safety timeout elapses, so the user
/// never sees the injected command or its echo.
///
/// A pre-spawned shell (warm pane or warm server) starts in the server CWD;
/// since a running process's CWD cannot be set externally, the shell moves
/// itself with `cd`. The shell must be at a fresh prompt so the injected line
/// runs immediately.
///
/// `syntax` must describe the shell actually running in `pane` (derive it with
/// [`rehome_syntax_for_shell`] from the effective `default-shell`); typing the
/// wrong dialect leaves stray text on screen and the pane in the wrong
/// directory (#600).
/// The directory a claimed spare moves to for a requested `-c` directory.
///
/// A directory the pane cannot enter (it does not exist, or it is a UNC
/// path) goes to the home directory, exactly as a cold spawn resolves it
/// ([`crate::util::usable_start_dir`]) and as tmux does (spawn.c falls back
/// to $HOME when the chdir fails). The spare used to be sent a `cd` to the
/// missing directory, which failed, so the pane stayed wherever the pool had
/// started it: the server's own working directory. `None` (home unusable
/// too) leaves the spare where it is, as a cold spawn then sets no directory.
pub(crate) fn rehome_target(dir: &str) -> Option<String> {
    crate::util::usable_start_dir(dir).map(|p| p.to_string_lossy().into_owned())
}

pub(crate) fn silent_rehome(pane: &mut Pane, dir: &str, syntax: RehomeSyntax) {
    use std::io::Write as _;
    let Some(target) = rehome_target(dir) else { return };
    let dir: &str = &target;
    let cd_cmd = rehome_command(dir, syntax);
    // Remember where the pane was ASKED to be, and where its process actually
    // is right now, which is wherever the pool spawned it, i.e. the server's
    // own working directory.  `#{pane_current_path}` reports the request until
    // the reading moves off that directory, so the answer is never "wherever
    // the psmux server happens to be running from" (#615 follow up).  The
    // reading is taken with the same function the format path uses, so the two
    // are directly comparable.
    let stale = pane
        .child_pid
        .and_then(crate::platform::process_info::get_foreground_cwd)
        .or_else(|| {
            // Unreadable right now (a spare still coming up can refuse the
            // handle for a moment).  The pool spawns its spares in the server's
            // own directory, so that is the reading to expect once it can be
            // taken, and the one value `#{pane_current_path}` must never answer
            // with for a pane that asked for somewhere else.
            std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned())
        })
        .map(|c| crate::util::normalize_dir_for_display(&c));
    crate::warm_trace!("rehome: pane={} dir={:?} current={:?}", pane.id, dir, stale);
    pane.cwd_hint = Some(crate::types::CwdHint {
        pid: pane.child_pid,
        requested: crate::util::normalize_dir_for_display(dir),
        stale,
        settled: std::sync::atomic::AtomicBool::new(false),
        reading_follows_cd: matches!(syntax, RehomeSyntax::PowerShell | RehomeSyntax::Cmd),
    });
    // Tell the vt100 parser to watch for the next screen-clear (CSI 2J/3J);
    // its arrival tells the layout serialiser the clear finished (event-driven).
    if let Ok(mut parser) = pane.term.lock() {
        parser.screen_mut().set_squelch_clear_pending(true);
    }
    // Reveal the pane when that clear arrives, or after 500ms as a fallback for
    // shells that never emit one — whichever happens first.
    pane.squelch_until = Some(Instant::now() + Duration::from_millis(500));
    let _ = pane.writer.write_all(cd_cmd.as_bytes());
    let _ = pane.writer.flush();
}

/// Does a spare started in `spawn_cwd` need re-homing to reach `dir`?
///
/// Only when it was started somewhere else. A spare is spawned with the
/// server's working directory as its `cwd`, and `new-window` / `split-window`
/// without `-c` ask for exactly that directory, so for the common creation the
/// transplanted shell is already where a cold spawn would have put it. Its
/// profile has run in that directory too, so whatever the profile did there is
/// what a cold spawn would also have done; re-homing would undo it, which the
/// cold path never does.
///
/// An unknown `spawn_cwd` keeps the old behaviour and re-homes.
pub(crate) fn spare_needs_rehome(spawn_cwd: Option<&std::ffi::OsStr>, dir: &str) -> bool {
    match spawn_cwd.and_then(|c| c.to_str()) {
        Some(c) => !crate::util::same_dir(c, dir),
        None => true,
    }
}

pub fn create_window(pty_system: &dyn portable_pty::PtySystem, app: &mut AppState, command: Option<&str>, start_dir: Option<&str>, empty: bool) -> io::Result<()> {
    create_window_with_env(pty_system, app, command, start_dir, empty, &[])
}

/// `create_window` plus per-pane environment from `new-window -e KEY=VALUE`
/// (tmux parity, issue #489). The extra variables are applied to the spawned
/// process only, after the session environment, so `-e` wins over
/// `set-environment`.
pub fn create_window_with_env(pty_system: &dyn portable_pty::PtySystem, app: &mut AppState, command: Option<&str>, start_dir: Option<&str>, empty: bool, extra_env: &[(String, String)]) -> io::Result<()> {
    // A caller's PATH that the pane inherits anyway changes nothing (#829):
    // drop it so the warm pool below stays usable.
    let extra_env_kept = client_path_override(extra_env, inherited_path(app).as_deref());
    let extra_env = extra_env_kept.as_slice();
    // #607: the new window's pane becomes the active one, so hand the pane
    // that is losing focus its own copy mode back before that happens and let
    // the new pane adopt its own (a fresh pane has none) afterwards.  Without
    // this the global `Mode::CopyMode` just stayed put and the brand new
    // window opened in copy mode.
    let prev_pane = crate::copy_mode::active_pane_id(app);
    crate::copy_mode::park_mode_on_active_pane(app);
    // ── Empty window (tmux new-window -E): a new window whose single pane has
    // no command/process. It renders blank until respawn-pane gives it one. ──
    if empty {
        let area = crate::resize_window::new_window_area(app);
        let rows = (if area.height > 1 { area.height } else { 30 }).max(MIN_PANE_DIM);
        let cols = (if area.width > 1 { area.width } else { 120 }).max(MIN_PANE_DIM);
        let pane_id = app.next_pane_id;
        if let Some(pane) = crate::popup::create_empty_pane(rows, cols, pane_id) {
            app.next_pane_id += 1;
            app.windows.push(Window { root: Node::Leaf(pane), active_path: vec![], name: hostname_cached(), id: app.next_win_id, area: crate::resize_window::new_window_area(app), window_size: None, window_options: Default::default(), activity_flag: false, bell_flag: false, silence_flag: false, last_output_time: std::time::Instant::now(), last_seen_version: 0, manual_rename: false, layout_index: 0, pane_mru: vec![pane_id], zoom_saved: None, linked_from: None, floating: Vec::new(), floating_focus: None });
            app.next_win_id += 1;
            crate::resize_window::note_window_created(app, app.next_win_id - 1);
            app.active_idx = app.windows.len() - 1;
            app.on_window_appended();
        }
        crate::copy_mode::retarget_mode_to_active_pane(app, prev_pane);
        return Ok(());
    }
    // ── Fast path: use pre-spawned warm pane when creating a default shell ──
    // The warm pane has its shell already loaded (~470ms for pwsh), so the
    // prompt appears instantly — matching wezterm's "instant tab" feel.
    // A `-c <dir>` is honoured by re-homing the transplanted shell (below), so
    // the warm pane is used even when start_dir is set (#107).
    //
    // Gated on `!default_shell_needs_fresh_eval(&app.default_shell)`: a
    // *static* custom `default-shell`/`default-command` is fine to
    // transplant — `for_post_config`/`for_option_change` already respawn the
    // warm pane with that exact command, so the pre-spawned process is
    // semantically identical to a fresh cold spawn (cwd correction still
    // happens below via `silent_rehome`). But a *dynamic* one containing a
    // format token like `#{pane_current_path}` cannot be satisfied by
    // transplanting an already-running process at all — the value has to be
    // resolved fresh, at consume time, against whichever pane is currently
    // active, which only the cold path's `expand_format` call does. Bypass
    // to cold-spawn in that case; mirrors new-session's own warm-claim gate,
    // which likewise skips warm entirely when a custom config is in play
    // (see `has_custom_config` in main.rs).
    // A warm pane's shell is already running, so `-e` vars can no longer be
    // injected into its environment — bypass the transplant when -e is used.
    let warm_eligible = command.is_none() && extra_env.is_empty() && !default_shell_needs_fresh_eval(&app.default_shell);
    // A ready spare if there is one, else the oldest warming spare, else
    // nothing and a cold spawn below. See `WarmPool::claim`.
    let (mut claimed, mut was_ready) = if warm_eligible { app.warm_pane.claim() } else { (None, false) };
    if warm_eligible && claimed.is_none() {
        // Empty, but refills are already on their way. See `await_inflight_spare`.
        let (c, r) = await_inflight_spare(app, WARM_INFLIGHT_WAIT);
        claimed = c;
        was_ready = r;
    }
    if warm_eligible {
        app.pool_trickle = false;
        app.warm_pane.note_claim(was_ready);
        raise_spares_if_surging(app);
        if !was_ready {
            crate::warm_trace!(
                "claim(new-window): NO READY SPARE (depth={} got_warming={}) -- surging",
                app.warm_pane.len(),
                claimed.is_some()
            );
        }
        // Start the replacement batch now. If this claim missed, the caller is
        // about to wait out a shell startup either way, and the batch should be
        // booting during that wait rather than after it.
        schedule_warm_refill(app);
    }
    // Nothing to hand over, so the cold path below needs an id of its own. See
    // `cold_spawn_pane_id`. Applies whether the pool was empty or the
    // transplant was bypassed outright (a command, `-e`, a dynamic
    // default-shell).
    let cold_id = if claimed.is_none() { Some(cold_spawn_pane_id(app)) } else { None };
    if let Some(mut wp) = claimed {
        crate::warm_trace!(
            "claim(new-window): pane={} spare_age={:.1}ms pool_left={} ready_left={} took={} last=\"{}\" inflight={} pool=[{}]",
            wp.pane_id,
            wp.spawned_at.elapsed().as_micros() as f64 / 1000.0,
            app.warm_pane.len(),
            app.warm_pane.ready_len(),
            wp.trace_token(std::time::Instant::now()),
            wp.trace_last_line(),
            app.warm_pane.inflight,
            app.warm_pane.trace_tokens()
        );
        // Resize to current terminal dimensions if they changed since pre-spawn
        let area = crate::resize_window::new_window_area(app);
        let rows = if area.height > 1 { area.height } else { 30 }.max(MIN_PANE_DIM);
        let cols = if area.width > 1 { area.width } else { 120 }.max(MIN_PANE_DIM);
        let need_resize = rows != wp.rows || cols != wp.cols;
        crate::warm_trace!("claim: transplant pane={} spare={}x{} target={}x{} need_resize={}", wp.pane_id, wp.cols, wp.rows, cols, rows, need_resize);
        // #450: the spare shell can die while idling in the pool (shell
        // crash, external kill, dead conhost).  Transplanting the corpse
        // yields a broken empty window that the reaper prunes one tick
        // later — the user sees prefix+c "open nothing" or flash a dead
        // pane.  Gate the transplant on child liveness; a failed ConPTY
        // resize doubles as a dead-conhost probe.  On a dead spare, fall
        // through to the synchronous cold-spawn path below.
        let mut live = warm_pane_is_live(&mut wp);
        if live && need_resize {
            let size = PtySize { rows, cols, pixel_width: 0, pixel_height: 0 };
            live = wp.master.resize(size).is_ok();
        }
        if live {
            // Reconcile parser dimensions and scrollback cap.  The cap
            // sync is the consume-time safety net for #271 — even if a
            // future caller forgets to invoke warm_pane_sync on a state
            // change, the parser is brought to the live value here.
            if let Ok(mut parser) = wp.term.lock() {
                if need_resize {
                    parser.screen_mut().set_size(rows, cols);
                }
                crate::warm_pane_sync::reconcile_consumed_parser(&mut parser, app);
            }
            let spare_cwd = wp.spawn_cwd.take();
            let epoch = std::time::Instant::now() - Duration::from_secs(2);
            let configured_shell = if app.default_shell.is_empty() { None } else { Some(app.default_shell.as_str()) };
            let mut pane = Pane { master: wp.master, writer: wp.writer, child: wp.child, term: wp.term, last_rows: rows, last_cols: cols, id: wp.pane_id, title: hostname_cached(), title_locked: false, child_pid: wp.child_pid, data_version: wp.data_version, last_title_check: epoch, last_infer_title: epoch, dead: false, dead_info: None, last_text_input: None, last_special_key: None, vt_bridge_cache: None, vti_mode_cache: None, mouse_input_cache: None, win32_input_latched: false, input_off: false, scroll_fg_cache: None, mouse_proto_owner: None, wheel_auth: None, cursor_shape: wp.cursor_shape, bell_pending: wp.bell_pending, cpr_pending: wp.cpr_pending, color_query_pending: wp.color_query_pending, copy_state: None, live_term: None, pane_style: None, pane_options: Default::default(), squelch_until: None, output_ring: wp.output_ring, spawned_at: Some(std::time::Instant::now()), start_command: String::new(), cwd_hint: None };
            foreground_claimed(app, &pane, was_ready);
            // A warm-pool spare is only claimed for a DEFAULT-SHELL pane
            // (`command.is_none()` gates this whole branch), so its
            // `#{pane_start_command}` is the empty string — the wrapper the
            // pool actually spawned (`powershell-pane.cmd`) is an
            // implementation detail and must never surface (#580).
            // Honour `-c <dir>`: silently re-home the transplanted warm shell.
            // The snippet has to be written in the dialect of the shell the
            // warm pane is actually running, which is whatever `default-shell`
            // was when the pool spawned it (#600). A spare that was started in
            // that directory is already there and is left alone: see
            // spare_needs_rehome.
            if let Some(dir) = start_dir.filter(|d| spare_needs_rehome(spare_cwd.as_deref(), d)) {
                let syntax = rehome_syntax_for_shell(configured_shell.unwrap_or(""));
                silent_rehome(&mut pane, dir, syntax);
            }
            let win_name = default_shell_name(None, configured_shell);
            let initial_pane_id = wp.pane_id;
            app.windows.push(Window { root: Node::Leaf(pane), active_path: vec![], name: win_name, id: app.next_win_id, area: crate::resize_window::new_window_area(app), window_size: None, window_options: Default::default(), activity_flag: false, bell_flag: false, silence_flag: false, last_output_time: std::time::Instant::now(), last_seen_version: 0, manual_rename: false, layout_index: 0, pane_mru: vec![initial_pane_id], zoom_saved: None, linked_from: None, floating: Vec::new(), floating_focus: None });
            app.next_win_id += 1;
            crate::resize_window::note_window_created(app, app.next_win_id - 1);
            app.active_idx = app.windows.len() - 1;
            app.on_window_appended();
            crate::copy_mode::retarget_mode_to_active_pane(app, prev_pane);
            return Ok(());
        }
        // Dead spare: make sure the corpse is fully gone, then cold-spawn.
        wp.child.kill().ok();
    }
    // ── Normal path: spawn a new ConPTY + shell synchronously ──
    // Use actual terminal size if known, otherwise fall back to defaults
    let area = crate::resize_window::new_window_area(app);
    let rows = if area.height > 1 { area.height } else { 30 }.max(MIN_PANE_DIM);
    let cols = if area.width > 1 { area.width } else { 120 }.max(MIN_PANE_DIM);
    let size = PtySize { rows, cols, pixel_width: 0, pixel_height: 0 };
    let pane_id = cold_id.unwrap_or(app.next_pane_id);
    crate::startup_trace::mark("srv.pty.open");
    let pair = pty_system
        .openpty(size)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("openpty error: {e}")))?;
    crate::startup_trace::mark("srv.pty.ready");

    // When no explicit command is given, use the configured default-shell
    // (from `set -g default-shell` / `default-command`).
    // Expand format variables like #{pane_current_path} at spawn time (#111).
    let expanded_shell = crate::format::expand_format(&app.default_shell, app);
    let mut shell_cmd = if command.is_some() {
        build_command_in(command, command_shell_for(&expanded_shell).as_deref(), app.env_shim, app.allow_predictions)
    } else if !expanded_shell.is_empty() {
        build_default_shell(&expanded_shell, app.env_shim, app.allow_predictions)
    } else {
        build_command(None, app.env_shim, app.allow_predictions)
    };
    // Override CWD if -c start_dir was specified. Route it through
    // usable_start_dir so a UNC or since-deleted directory falls back to home
    // instead of killing the pane shell at spawn time — see that function for
    // why this belongs here rather than in each caller.
    if let Some(dir) = start_dir {
        if let Some(usable) = crate::util::usable_start_dir(dir) {
            shell_cmd.cwd(usable);
        }
    }
    set_tmux_env(&mut shell_cmd, pane_id, app.control_port, app.socket_name.as_deref(), &app.session_name, app.claude_code_fix_tty, app.claude_code_force_interactive);
    set_host_colors_env(&mut shell_cmd, app.host_colors.as_ref());
    apply_user_environment(&mut shell_cmd, &app.environment);
    apply_env_removals(&mut shell_cmd, &app.env_scopes.child_removals(&app.environment));
    // new-window -e KEY=VALUE (#489): pane-scoped env, applied last so it
    // overrides the session environment, matching tmux.
    for (k, v) in extra_env { shell_cmd.env(k, v); }
    // The command's own `cd`/`env` run inside sh after all of that (#1077).
    apply_launch_overrides(&mut shell_cmd, command);
    if crate::startup_trace::on() {
        crate::startup_trace::mark_detail("srv.child.argv", &format!("{:?}", shell_cmd.get_argv()));
    }
    let child = pair
        .slave
        .spawn_command(shell_cmd)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("spawn shell error: {e}")))?;
    crate::startup_trace::mark("srv.child.spawned");
    // On Windows ConPTY the slave handle MUST be closed after spawning so the
    // child owns the sole reference to the console input pipe.  Leaving it open
    // causes "The handle is invalid" IOExceptions inside the child process.
    drop(pair.slave);

    let scrollback = app.history_limit as u32;
    let mut parser = vt100::Parser::new(size.rows, size.cols, scrollback as usize);
    parser.screen_mut().set_allow_alternate_screen(app.allow_alternate_screen);
    let term: Arc<Mutex<vt100::Parser>> = Arc::new(Mutex::new(parser));
    let term_reader = term.clone();
    let data_version = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let dv_writer = data_version.clone();
    let cursor_shape = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(CURSOR_SHAPE_UNSET));
    let cs_writer = cursor_shape.clone();
    let bell_pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bell_writer = bell_pending.clone();
    let cpr_pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cpr_writer = cpr_pending.clone();
    let color_query_pending = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let cq_writer = color_query_pending.clone();
    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("clone reader error: {e}")))?;

    let output_ring = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::<u8>::new()));
    let child_pid = crate::platform::mouse_inject::get_child_pid(&*child);
    spawn_reader_thread(reader, term_reader, dv_writer, cs_writer, bell_writer, cpr_writer, cq_writer, output_ring.clone(), pane_id, child_pid);

    let configured_shell = if app.default_shell.is_empty() { None } else { Some(app.default_shell.as_str()) };
    let mut pty_writer = spawn_pane_write_queue(pair.master.take_writer()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("take writer error: {e}")))?);
    conpty_preemptive_dsr_response(&mut *pty_writer);
    crate::pane::wire_resize_prime(&*pair.master, &*pty_writer);
    let epoch = std::time::Instant::now() - Duration::from_secs(2);
    let pane = Pane { master: pair.master, writer: pty_writer, child, term, last_rows: size.rows, last_cols: size.cols, id: pane_id, title: hostname_cached(), title_locked: false, child_pid, data_version, last_title_check: epoch, last_infer_title: epoch, dead: false, dead_info: None, last_text_input: None, last_special_key: None, vt_bridge_cache: None, vti_mode_cache: None, mouse_input_cache: None, win32_input_latched: false, input_off: false, scroll_fg_cache: None, mouse_proto_owner: None, wheel_auth: None, cursor_shape, bell_pending, cpr_pending, color_query_pending, copy_state: None, live_term: None, pane_style: None, pane_options: Default::default(), squelch_until: None, output_ring, spawned_at: Some(std::time::Instant::now()), start_command: start_command_raw(command), cwd_hint: None };
    if pane_id == app.next_pane_id {
        app.next_pane_id += 1;
    }
    let win_name = command.map(|c| default_shell_name(Some(c), None)).unwrap_or_else(|| default_shell_name(None, configured_shell));
    if !warm_eligible {
        hold_pool_for_cold_pane(app, &pane);
    }
    app.windows.push(Window { root: Node::Leaf(pane), active_path: vec![], name: win_name, id: app.next_win_id, area: crate::resize_window::new_window_area(app), window_size: None, window_options: Default::default(), activity_flag: false, bell_flag: false, silence_flag: false, last_output_time: std::time::Instant::now(), last_seen_version: 0, manual_rename: false, layout_index: 0, pane_mru: vec![pane_id], zoom_saved: None, linked_from: None, floating: Vec::new(), floating_focus: None });
    app.next_win_id += 1;
    crate::resize_window::note_window_created(app, app.next_win_id - 1);
    app.active_idx = app.windows.len() - 1;
    app.on_window_appended();
    crate::copy_mode::retarget_mode_to_active_pane(app, prev_pane);
    Ok(())
}

/// #450: is the pooled spare shell still alive?  A warm pane can die while
/// idling — the shell can crash (e.g. pwsh FailFast on a broken console
/// read), be killed externally, or lose its conhost.  `Ok(None)` from
/// `try_wait` is the only state in which a transplant is safe; both a
/// reported exit and a wait error mean the child is unusable.
pub fn warm_pane_is_live(wp: &mut crate::types::WarmPane) -> bool {
    matches!(wp.child.try_wait(), Ok(None))
}

/// Pre-spawn a shell in the background so the next `new-window` (default shell,
/// no custom command) can transplant it instantly.  The returned `WarmPane` has
/// its reader thread already running — by the time the user creates a new window
/// (typically 500ms+), pwsh will have fully loaded its profile and the prompt
/// is ready.
pub fn spawn_warm_pane(pty_system: &dyn portable_pty::PtySystem, app: &mut AppState) -> io::Result<crate::types::WarmPane> {
    let params = warm_spawn_params(app)
        .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "warm panes disabled"))?;
    let out = spawn_warm_pane_from(pty_system, &params);
    // Synchronous spawn: the caller owns the result the instant this returns,
    // on the same thread that would run a teardown, so nothing is in flight
    // afterwards (#686).
    crate::warm_pane_sync::inflight::release(params.pane_id);
    out
}

/// A spare handed to a creation is somebody's pane from now on: give its
/// shell the class every pane of this server has, which is the cold spawn
/// class unless the server is itself an unclaimed standby.
/// A surge means the pool's spares are wanted now, not maybe later: put the
/// ones that booted below normal at the class of the panes they will become.
fn raise_spares_if_surging(app: &AppState) {
    if app.is_warm_server() || crate::platform::spare_is_speculative(app.warm_pane.is_surging()) {
        return;
    }
    for wp in app.warm_pane.iter() {
        if let Some(pid) = wp.child_pid {
            crate::platform::set_shell_priority(pid, false);
        }
    }
}

/// A spare handed to a creation. One that was ready is the user's pane at
/// once. One still booting is raised at once too when it is the only claimed
/// shell still on its way to a prompt; any further one keeps the speculative
/// class until its prompt shows (or `spare_boot::claim_raise_delay` at most),
/// so a run of commands does not put a batch of normal class boots beside
/// the next command. See `spare_boot::raise_when_booted`.
fn foreground_claimed(app: &AppState, pane: &Pane, was_ready: bool) {
    if !was_ready && !app.is_warm_server() {
        if let (Some(wait), Some(pid)) = (crate::spare_boot::claim_raise_delay(), pane.child_pid) {
            if !crate::spare_boot::raise_when_booted(pid, pane.term.clone(), pane.data_version.clone(), std::time::Instant::now() + wait) {
                return;
            }
        }
    }
    foreground_shell(app, pane.child_pid)
}

fn foreground_shell(app: &AppState, child_pid: Option<u32>) {
    // A pane of an unclaimed standby stays speculative; the claim raises it.
    if app.is_warm_server() {
        return;
    }
    if let Some(pid) = child_pid {
        crate::platform::foreground_shell_tree(pid);
    }
}

/// Take one finished refill off the channel and put it in the pool, or drop it.
///
/// Shared by the server loop's drain and by [`await_inflight_spare`], because
/// both have to apply the same two rules: release the reservation, and refuse a
/// spare whose palette the server has already disowned. A spawn that was already
/// in flight when the palette changed lands carrying the OLD palette, and the
/// palette is planted in the child's environment, so letting it through would
/// hand the next window colours the server no longer has (#473 follow up).
pub fn land_spare(app: &mut AppState, slot: Option<crate::types::WarmPane>) {
    app.warm_pane.inflight = app.warm_pane.inflight.saturating_sub(1);
    match slot {
        Some(mut wp) => {
            // The server owns this child now: whatever happens to it below, it
            // is either in the pool (covered by `WarmPool::kill_all`) or killed
            // right here, so the teardown reaper must stop tracking it (#686).
            crate::warm_pane_sync::inflight::release(wp.pane_id);
            if wp.host_colors != app.host_colors {
                if let Some(pid) = wp.child_pid {
                    crate::platform::process_kill::kill_pid_tree(pid);
                }
                wp.child.kill().ok();
                crate::warm_trace!(
                    "pool: dropped a spare that landed with a stale palette, depth={} inflight={}",
                    app.warm_pane.len(), app.warm_pane.inflight
                );
            } else {
                let (id, pid) = (wp.pane_id, wp.child_pid);
                // Spawned before a surge opened: wanted now, see
                // `raise_spares_if_surging`.
                if let Some(p) = pid {
                    if !app.is_warm_server() && !crate::platform::spare_is_speculative(app.warm_pane.is_surging()) {
                        crate::platform::set_shell_priority(p, false);
                    }
                }
                app.warm_pane.push(wp);
                crate::warm_trace!(
                    "pool: spare landed pane={} pid={:?}, depth={} inflight={}",
                    id, pid, app.warm_pane.len(), app.warm_pane.inflight
                );
            }
        }
        None => {
            crate::warm_trace!(
                "pool: refill failed, depth={} inflight={}",
                app.warm_pane.len(), app.warm_pane.inflight
            );
        }
    }
}

/// How long a claim will wait for a spare that is already being spawned before
/// giving up and spawning its own.
///
/// This used to be 80ms, "a little over two" of the 20 to 37ms a refill took to
/// post its spare back. That figure was measured when spawns were serialised,
/// which means it was the cost of ONE `CreateProcessW` with the machine
/// otherwise idle. A surge now runs [`WARM_SPAWN_CONCURRENCY`] of them at once
/// and each costs 90 to 190ms, so 80ms expired every single time, and what
/// follows a timeout is not merely one cold spawn (#686):
///
///   the claim cold spawns and takes the next pane id, which raises the pool's
///   issued floor above every id the in flight batch reserved, so all of those
///   spares are killed the moment they land ("spare landed, depth=0" in the
///   trace); the pool is then empty again, schedules another full batch, and
///   the next claim repeats it. A burst of ten new windows spawned and killed
///   fifty shells this way and its p50 was 251ms.
///
/// Waiting instead costs at most this budget and usually ends in an in flight
/// spare, which keeps the ids monotonic and the treadmill from ever starting.
/// Past the budget the caller still cold spawns exactly as before.
///
/// The budget was 250ms, "the slowest spawn measured at the current
/// concurrency" in September 2026. By 2026-10-04 a `CreateProcessW` of the
/// Store pwsh inside a surge measured 290 to 350ms at its median (Windows
/// batches the package activations of processes that start together, see
/// docs/warm-sessions.md), so the wait expired on an ordinary burst: the surge
/// suite traced 1 to 2 of ten claims cold spawning, each of them a fourth
/// shell starting beside the surge, the late batch refused below the floor and
/// killed, and the creation that paid for it took 1.4 to 1.5s instead of 0.7
/// to 0.9. The wait ends the moment the in flight spare lands, and a cold
/// spawn would have to run its own `CreateProcessW` from zero beside the same
/// surge, so it cannot land sooner than the spare it gave up on: the only
/// spawn worth abandoning is one that is stuck. A second bounds that.
pub const WARM_INFLIGHT_WAIT: std::time::Duration = std::time::Duration::from_millis(1000);

/// A claim found nothing, but refills are already in flight. Wait briefly for
/// the next one to land and use that, instead of spawning a further shell.
///
/// Two things make this the right answer rather than a cold spawn.
///
/// Ids. A spare's pane id is allocated when it is spawned, because it is planted
/// in the shell as TMUX_PANE and a child's environment cannot be rewritten. A
/// cold spawn takes an id above every id the in flight refills reserved, so those
/// spares can never be handed out afterwards without the visible sequence going
/// backwards, and retiring up to eight warming shells to keep it monotonic cost
/// the next creations their spare too (split p90 327 ms, two slow in ten).
/// Waiting keeps them.
///
/// Time. A refill thread posts its spare back as soon as `CreateProcess` returns,
/// measured at 20 to 37 ms, and the shell inside it is already starting. A cold
/// spawn costs that same call on the loop thread AND begins its shell startup
/// from zero. So the wait is never the slower choice.
///
/// Bounded: past the budget, the caller cold spawns as before.
pub fn await_inflight_spare(
    app: &mut AppState,
    budget: std::time::Duration,
) -> (Option<crate::types::WarmPane>, bool) {
    if app.warm_pane.inflight == 0 {
        return (None, false);
    }
    // Taken out and put back, as the plugin drain does with `control_rx`: the
    // receiver cannot be borrowed from `app` while `app` is also being mutated.
    let Some(rx) = app.warm_refill_rx.take() else { return (None, false) };
    let deadline = std::time::Instant::now() + budget;
    let mut out = (None, false);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left) {
            Ok(slot) => {
                land_spare(app, slot);
                let got = app.warm_pane.claim();
                if got.0.is_some() {
                    crate::warm_trace!(
                        "claim: waited {:.1}ms for an in flight spare instead of cold spawning",
                        budget.saturating_sub(deadline.saturating_duration_since(std::time::Instant::now())).as_micros() as f64 / 1000.0
                    );
                    out = got;
                    break;
                }
                if app.warm_pane.inflight == 0 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    app.warm_refill_rx = Some(rx);
    out
}

/// How many spare shells may be inside `CreateProcessW` at the same time.
///
/// Not unbounded, and the measurement is the whole argument (#686). Spawns used
/// to be fully serialised by the console state lock, so a surge of eight cost
/// 45ms, then 90, then 135, up to 504ms for the last one. Letting all eight run
/// at once fixed the staircase and broke something else: eight `CreateProcessW`
/// plus eight booting pwsh saturate the machine, so each spawn cost 130 to
/// 330ms instead of 45ms, and the FIRST spare no longer landed inside
/// [`WARM_INFLIGHT_WAIT`]. Every claim then timed out, cold spawned, raised the
/// pool's issued floor, and killed the whole in flight batch on arrival, which
/// spawned another eight: a burst of ten new windows produced sixty shells and
/// a p50 of 251ms, worse than the serialised build.
///
/// Four is where the measurement puts the knee on this machine: three
/// concurrent spawns cost ~64ms each, five cost ~99ms, eight cost 130ms and up.
/// At four the per spawn cost stays near the single spawn figure, so the first
/// spare still lands inside the claim's wait budget, and eight spares take two
/// short waves instead of one long queue.
pub const WARM_SPAWN_CONCURRENCY: usize = 4;

static WARM_SPAWN_SLOTS: (std::sync::Mutex<usize>, std::sync::Condvar) =
    (std::sync::Mutex::new(0), std::sync::Condvar::new());

/// A permit to be inside a ConPTY spawn. Released on drop.
pub struct WarmSpawnPermit;

impl Drop for WarmSpawnPermit {
    fn drop(&mut self) {
        let (m, cv) = &WARM_SPAWN_SLOTS;
        let mut n = m.lock().unwrap_or_else(|e| e.into_inner());
        *n = n.saturating_sub(1);
        cv.notify_one();
    }
}

/// Wait for a spawn slot. `None` means the server is tearing down and this
/// spawn must not happen at all, which is also what keeps the teardown reaper
/// from waiting out its budget on threads that never created a process.
///
/// Only the background spare spawner queues here. A cold spawn on the loop
/// thread is a user waiting on a window, so it never queues behind spares.
pub fn warm_spawn_permit() -> Option<WarmSpawnPermit> {
    let (m, cv) = &WARM_SPAWN_SLOTS;
    let mut n = m.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if crate::warm_pane_sync::inflight::is_tearing_down() {
            return None;
        }
        if *n < WARM_SPAWN_CONCURRENCY {
            *n += 1;
            return Some(WarmSpawnPermit);
        }
        // Timed, so the teardown check above is re-run rather than waited on.
        let (g, _) = cv
            .wait_timeout(n, std::time::Duration::from_millis(5))
            .unwrap_or_else(|e| e.into_inner());
        n = g;
    }
}

/// Bring the spare pool up to its effective target, spawning each missing
/// spare on its own thread.
///
/// Called from the server loop every tick AND from each claim site. The claim
/// site matters more than it looks: a claim that finds no ready spare falls
/// through to a synchronous cold spawn that blocks the loop for a whole shell
/// startup, so a refill left to "the next loop tick" would not begin until the
/// slow creation the user is waiting for had already finished. Scheduling here
/// means the replacement batch boots *while* that cold spawn is happening.
///
/// Nothing happens when the pool is off (`warm off`, `warm-pool-size 0`,
/// `PSMUX_NO_WARM`): those produce a target of zero, hence no deficit. The
/// thread count is bounded by [`crate::types::WARM_POOL_SURGE_MAX`].
/// The refill right after the boot hold trickles: one spare booting at a time
/// until one is ready, so the shell a user's next creation will wait on boots
/// with at most one companion (one pwsh 7 beside another costs it ~70 ms, two
/// cost ~110 ms). A claim ends the trickle (the claim sites clear the flag),
/// and so does the first ready spare.
pub fn trickle_deficit(trickle: &mut bool, pool: &crate::types::WarmPool, deficit: usize) -> usize {
    if !*trickle {
        return deficit;
    }
    if pool.ready_len() > 0 {
        *trickle = false;
        return deficit;
    }
    let booting = pool.inflight + (pool.len() - pool.ready_len());
    deficit.min(1usize.saturating_sub(booting))
}

/// The pane id for a creation that is about to cold spawn instead of taking a
/// spare.
///
/// A spare's id is reserved when it is spawned (it is the shell's TMUX_PANE),
/// so every pooled spare holds an id below `next_pane_id`. When the pool can
/// give one up ([`crate::types::WarmPool::yield_front_id`]) this creation takes
/// the lowest of them and only that spare is retired: ids still come out in
/// creation order, as tmux numbers them, and the rest of the pool stays warm.
/// Otherwise it takes `next_pane_id`, and every spare below that is retired
/// and refused on arrival, since handing one out later would walk the visible
/// sequence backwards (`%2 %3 %12 %4`).
pub fn cold_spawn_pane_id(app: &mut AppState) -> usize {
    if let Some(id) = app.warm_pane.yield_front_id() {
        crate::warm_trace!(
            "pool: cold spawn takes reserved id {} from the pool front, {} spare(s) kept",
            id,
            app.warm_pane.len()
        );
        return id;
    }
    let dropped = app.warm_pane.set_issued_floor(app.next_pane_id);
    if dropped > 0 {
        crate::warm_trace!(
            "pool: id floor raised to {}, discarded {} spare(s) whose ids are now in the past",
            app.next_pane_id, dropped
        );
    }
    app.next_pane_id
}

/// Keep the pool's refill back while a pane that bypassed the pool (a command,
/// `-e`, a dynamic default-shell) starts.
///
/// The refill for the spare that pane retired would otherwise boot a shell
/// beside the command the user is waiting on, and a pwsh booting beside another
/// costs it ~70 ms (see [`crate::types::BootHold`]). The hold is the one a
/// starting server uses: it lets go once the pane has drawn something, or gone
/// quiet, or after [`crate::types::WARM_READY_MAX_WAIT`] at most. Claims are not
/// held, only the spawning of replacements.
fn hold_pool_for_cold_pane(app: &mut AppState, pane: &Pane) {
    if !app.warm_enabled || app.warm_pane.target == 0 {
        return;
    }
    let now = std::time::Instant::now();
    let hold = app.boot_hold.get_or_insert_with(|| crate::types::BootHold::new(now));
    if hold.watch(pane.id, pane.data_version.clone(), pane.term.clone(), now) {
        crate::warm_trace!("pool: boot hold watching cold pane={}", pane.id);
    }
}

pub fn schedule_warm_refill(app: &mut AppState) {
    if !app.warm_enabled {
        return;
    }
    // A shell somebody is waiting on is still booting (`types::BootHold`):
    // a claim during the hold cold spawns alone and the refill waits for it.
    if app.boot_hold.is_some() {
        return;
    }
    let Some(tx) = app.warm_refill_tx.clone() else { return };
    let standby = app.is_warm_server();
    let target = app.warm_pane.effective_target(standby);
    let deficit = trickle_deficit(&mut app.pool_trickle, &app.warm_pane, app.warm_pane.deficit_for(target));
    // Never more than `boot_cap` spares booting at once (processors - 1): a
    // surge still grows the pool to its target, a few shells at a time, so it
    // cannot take every core from the command the user just ran. See
    // `types::boot_cap_for_cpus`.
    let deficit = deficit.min(app.warm_pane.boot_cap.saturating_sub(app.warm_pane.booting()));
    for _ in 0..deficit {
        let Some(params) = warm_spawn_params(app) else { break };
        let spawn_pane_id = params.pane_id;
        let tx = tx.clone();
        app.warm_pane.inflight += 1;
        crate::warm_trace!(
            "pool: refill scheduled pane={} (depth={} ready={} inflight={} target={} surging={})",
            params.pane_id,
            app.warm_pane.len(),
            app.warm_pane.ready_len(),
            app.warm_pane.inflight,
            target,
            app.warm_pane.is_surging()
        );
        let started = std::thread::Builder::new()
            .name("psmux-warm-spawn".into())
            .spawn(move || {
                let Some(_permit) = warm_spawn_permit() else {
                    // Teardown began before this spawn started: no process was
                    // ever created, so there is nothing for the reaper to kill.
                    crate::warm_pane_sync::inflight::release(params.pane_id);
                    let _ = tx.send(None);
                    return;
                };
                let pty = portable_pty::native_pty_system();
                match spawn_warm_pane_from(&*pty, &params) {
                    Ok(wp) => {
                        let _ = tx.send(Some(wp));
                    }
                    Err(e) => {
                        crate::warm_trace!("pool: refill FAILED pane={}: {e}", params.pane_id);
                        // Nothing survives a failed spawn, so the reaper has
                        // nothing to chase. `record_pid` already dropped the
                        // entry on the shutdown path; this covers a genuine
                        // spawn failure.
                        crate::warm_pane_sync::inflight::release(params.pane_id);
                        // `None` still releases the reservation. Without it the
                        // pool would believe a spare is forever on its way.
                        let _ = tx.send(None);
                    }
                }
            });
        if started.is_err() {
            app.warm_pane.inflight -= 1;
            crate::warm_pane_sync::inflight::release(spawn_pane_id);
            break;
        }
    }
}

/// Everything `spawn_warm_pane_from` needs, snapshotted off `AppState`.
///
/// The snapshot exists so the actual spawn can run on a background thread:
/// `AppState` is owned by the server loop and cannot cross a thread boundary,
/// but a plain value like this can. Taken on the loop thread (it allocates the
/// pane id and resolves format variables against live state), consumed
/// wherever is convenient.
#[derive(Clone)]
pub struct WarmSpawnParams {
    pub rows: u16,
    pub cols: u16,
    pub expanded_shell: String,
    pub env_shim: bool,
    pub allow_predictions: bool,
    pub pane_id: usize,
    pub control_port: Option<u16>,
    pub socket_name: Option<String>,
    pub session_name: String,
    pub claude_code_fix_tty: bool,
    pub claude_code_force_interactive: bool,
    pub host_colors: Option<crate::types::HostColors>,
    pub environment: std::collections::HashMap<String, String>,
    /// Names a child must not inherit (`set-environment -r` / `-h`, #775).
    pub env_removals: Vec<String>,
    pub history_limit: usize,
    pub allow_alternate_screen: bool,
    /// What the child runs. Always the default shell for a pool spare; a
    /// starting server's first pane can be a command (see `boot_spawn_params`).
    pub boot: BootCommand,
    /// Nobody is using this shell yet (a pool spare, or the first pane of an
    /// unclaimed standby), so it boots below normal priority until it is
    /// handed to a user. See `platform::shell_priority_class`.
    pub speculative: bool,
}

/// What a starting server's first window runs, so it can be spawned before the
/// session registry and the config instead of after them (`run_server`).
#[derive(Clone, PartialEq)]
pub enum BootCommand {
    DefaultShell,
    /// `new-session "<command>"`, through the same `build_command` the first
    /// window would have used.
    Command(String),
    /// `new-session -- prog args`, through `build_raw_command`.
    Raw(Vec<String>),
}

/// Snapshot the spawn inputs and reserve a pane id. Returns `None` when the
/// pool is disabled, which is the one thing the caller must not paper over.
pub fn warm_spawn_params(app: &mut AppState) -> Option<WarmSpawnParams> {
    if !app.warm_enabled {
        return None;
    }
    let mut p = boot_spawn_params(app, BootCommand::DefaultShell);
    p.speculative = crate::platform::spare_is_speculative(app.warm_pane.is_surging());
    Some(p)
}

/// The same snapshot for a starting server's first pane, whatever it runs and
/// whether or not the spare pool is on: this pane is the session's own first
/// window spawned early, not a spare.
pub fn boot_spawn_params(app: &mut AppState, boot: BootCommand) -> WarmSpawnParams {
    // The first pane starts before the config has run, at the size run_server
    // set from -x/-y (or the default); the window made after the config has
    // its final size, and the pane follows it.
    let area = app.client_area;
    let rows = if area.height > 1 { area.height } else { 30 }.max(MIN_PANE_DIM);
    let cols = if area.width > 1 { area.width } else { 120 }.max(MIN_PANE_DIM);
    // Expand format variables like #{pane_current_path} at spawn time (#111).
    // Must happen here, on the loop thread, while `app` is in hand.
    let expanded_shell = crate::format::expand_format(&app.default_shell, app);
    let pane_id = app.next_pane_id;
    app.next_pane_id += 1;
    // Track the spawn from the moment it is issued, so a teardown that happens
    // while it is still inside CreateProcessW can still reap the shell (#686).
    crate::warm_pane_sync::inflight::issue(pane_id);
    WarmSpawnParams {
        rows,
        cols,
        expanded_shell,
        env_shim: app.env_shim,
        allow_predictions: app.allow_predictions,
        pane_id,
        control_port: app.control_port,
        socket_name: app.socket_name.clone(),
        session_name: app.session_name.clone(),
        claude_code_fix_tty: app.claude_code_fix_tty,
        claude_code_force_interactive: app.claude_code_force_interactive,
        host_colors: app.host_colors.clone(),
        environment: app.environment.clone(),
        env_removals: app.env_scopes.child_removals(&app.environment),
        history_limit: app.history_limit,
        allow_alternate_screen: app.allow_alternate_screen,
        boot,
        // A starting server's first pane is the session's own window, which
        // somebody is waiting on, unless the server is a standby.
        speculative: crate::platform::shell_is_speculative(false, app.is_warm_server()),
    }
}

/// Whether a first pane spawned from `early` before the config ran is still
/// exactly what a spawn now would produce. Every input that reaches the
/// child's command line or environment block is compared; anything else (the
/// scrollback cap, the alternate screen flag) is a parser setting and is
/// reconciled on adoption. A config `set-environment -g` lives in the process
/// environment the early child already copied, so any is a mismatch.
pub fn boot_params_match(early: &WarmSpawnParams, app: &AppState) -> bool {
    let why = boot_params_mismatch(early, app);
    if let Some(w) = why {
        crate::startup_trace::mark_detail("srv.boot.respawn", w);
    }
    why.is_none()
}

fn boot_params_mismatch(early: &WarmSpawnParams, app: &AppState) -> Option<&'static str> {
    if early.boot == BootCommand::DefaultShell
        && early.expanded_shell != crate::format::expand_format(&app.default_shell, app)
    {
        return Some("default-shell");
    }
    if early.env_shim != app.env_shim { return Some("env_shim"); }
    if early.allow_predictions != app.allow_predictions { return Some("allow-predictions"); }
    if early.control_port != app.control_port
        || early.socket_name != app.socket_name
        || early.session_name != app.session_name
    {
        return Some("identity");
    }
    if early.claude_code_fix_tty != app.claude_code_fix_tty
        || early.claude_code_force_interactive != app.claude_code_force_interactive
    {
        return Some("claude-code options");
    }
    if early.host_colors != app.host_colors { return Some("host colors"); }
    if !app.env_scopes.global_set.is_empty() || !app.env_scopes.global_removed.is_empty() {
        return Some("set-environment -g");
    }
    // A removal only changes a child that would otherwise have the name. The
    // update-environment seed (#775) records a removal for every listed name
    // the start environment lacks, and the early child lacks those already.
    let effective = |v: &[String]| -> std::collections::BTreeSet<String> {
        v.iter()
            .filter(|k| std::env::var_os(k.as_str()).is_some() || early.environment.contains_key(k.as_str()) || app.environment.contains_key(k.as_str()))
            .cloned()
            .collect()
    };
    if effective(&early.env_removals) != effective(&app.env_scopes.child_removals(&app.environment)) {
        return Some("environment removals");
    }
    // Names the update-environment seed copied from the start environment
    // (#775) carry values the early child inherited from that same
    // environment, so they are not a difference.
    let seeded = &app.env_scopes.seeded;
    let now: std::collections::HashMap<&String, &String> =
        app.environment.iter().filter(|(k, _)| !seeded.contains(*k)).collect();
    let then: std::collections::HashMap<&String, &String> =
        early.environment.iter().filter(|(k, _)| !seeded.contains(*k)).collect();
    if now != then {
        if crate::startup_trace::on() {
            let mut diff: Vec<String> = now.iter().filter(|(k, v)| then.get(*k) != Some(*v)).map(|(k, _)| (*k).clone()).collect();
            diff.extend(then.keys().filter(|k| !now.contains_key(*k)).map(|k| format!("-{}", k)));
            crate::startup_trace::mark_detail("srv.boot.envdiff", &diff.join(","));
        }
        return Some("environment");
    }
    None
}

/// Install a first pane spawned early by `run_server` as the session's first
/// window, exactly as `create_window` / `create_window_raw` would have built it.
pub fn adopt_boot_pane(app: &mut AppState, wp: crate::types::WarmPane, boot: &BootCommand) {
    let prev_pane = crate::copy_mode::active_pane_id(app);
    crate::copy_mode::park_mode_on_active_pane(app);
    if let Ok(mut parser) = wp.term.lock() {
        crate::warm_pane_sync::reconcile_consumed_parser(&mut parser, app);
    }
    let (start_command, win_name) = match boot {
        BootCommand::Command(c) => (start_command_raw(Some(c)), default_shell_name(Some(c), None)),
        BootCommand::Raw(args) => (
            start_command_raw_argv(args),
            std::path::Path::new(&args[0]).file_stem().and_then(|s| s.to_str()).unwrap_or(&args[0]).to_string(),
        ),
        BootCommand::DefaultShell => {
            let configured = if app.default_shell.is_empty() { None } else { Some(app.default_shell.as_str()) };
            (String::new(), default_shell_name(None, configured))
        }
    };
    let epoch = std::time::Instant::now() - Duration::from_secs(2);
    let pane_id = wp.pane_id;
    let pane = Pane { master: wp.master, writer: wp.writer, child: wp.child, term: wp.term, last_rows: wp.rows, last_cols: wp.cols, id: pane_id, title: hostname_cached(), title_locked: false, child_pid: wp.child_pid, data_version: wp.data_version, last_title_check: epoch, last_infer_title: epoch, dead: false, dead_info: None, last_text_input: None, last_special_key: None, vt_bridge_cache: None, vti_mode_cache: None, mouse_input_cache: None, win32_input_latched: false, input_off: false, scroll_fg_cache: None, mouse_proto_owner: None, wheel_auth: None, cursor_shape: wp.cursor_shape, bell_pending: wp.bell_pending, cpr_pending: wp.cpr_pending, color_query_pending: wp.color_query_pending, copy_state: None, live_term: None, pane_style: None, pane_options: Default::default(), squelch_until: None, output_ring: wp.output_ring, spawned_at: Some(wp.spawned_at), start_command, cwd_hint: None };
    // Booted below normal if this server was a standby then; a claim that
    // came first already made it a session, so the pane is the user's now.
    foreground_shell(app, pane.child_pid);
    app.windows.push(Window { root: Node::Leaf(pane), active_path: vec![], name: win_name, id: app.next_win_id, area: crate::resize_window::new_window_area(app), window_size: None, window_options: Default::default(), activity_flag: false, bell_flag: false, silence_flag: false, last_output_time: std::time::Instant::now(), last_seen_version: 0, manual_rename: false, layout_index: 0, pane_mru: vec![pane_id], zoom_saved: None, linked_from: None, floating: Vec::new(), floating_focus: None });
    app.next_win_id += 1;
    crate::resize_window::note_window_created(app, app.next_win_id - 1);
    app.active_idx = app.windows.len() - 1;
    app.on_window_appended();
    crate::copy_mode::retarget_mode_to_active_pane(app, prev_pane);
}

/// Create one spare shell from a snapshot. Touches no shared state, so it is
/// safe to call from the background spawner thread.
pub fn spawn_warm_pane_from(pty_system: &dyn portable_pty::PtySystem, p: &WarmSpawnParams) -> io::Result<crate::types::WarmPane> {
    let t0 = std::time::Instant::now();
    let (rows, cols) = (p.rows, p.cols);
    let size = PtySize { rows, cols, pixel_width: 0, pixel_height: 0 };
    let pair = pty_system
        .openpty(size)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("openpty error: {e}")))?;
    let t_openpty = t0.elapsed();
    let mut shell_cmd = match &p.boot {
        BootCommand::Raw(args) => build_raw_command(args),
        BootCommand::Command(c) => build_command_in(Some(c.as_str()), command_shell_for(&p.expanded_shell).as_deref(), p.env_shim, p.allow_predictions),
        BootCommand::DefaultShell => if !p.expanded_shell.is_empty() {
            build_default_shell(&p.expanded_shell, p.env_shim, p.allow_predictions)
        } else {
            build_command(None, p.env_shim, p.allow_predictions)
        },
    };
    let pane_id = p.pane_id;
    set_tmux_env(&mut shell_cmd, pane_id, p.control_port, p.socket_name.as_deref(), &p.session_name, p.claude_code_fix_tty, p.claude_code_force_interactive);
    set_host_colors_env(&mut shell_cmd, p.host_colors.as_ref());
    apply_user_environment(&mut shell_cmd, &p.environment);
    apply_env_removals(&mut shell_cmd, &p.env_removals);
    let spawn_cwd = shell_cmd.get_cwd().cloned();
    // A teardown that began while this thread was opening the pty: do not
    // create a shell now. Creating it would only make the reaper wait out a
    // whole CreateProcessW for a spare nobody will ever claim (#686).
    if crate::warm_pane_sync::inflight::is_tearing_down() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "server is shutting down; spare not spawned"));
    }
    let t_spawn0 = std::time::Instant::now();
    let child = pair.slave
        .spawn_command(shell_cmd)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("spawn shell error: {e}")))?;
    let t_spawn = t_spawn0.elapsed();
    let console_wait = portable_pty::last_spawn_console_wait_us();
    let os_create = portable_pty::last_spawn_create_us();
    // The pid exists now, so the server can reap this shell even if it never
    // becomes a pool member (#686). A `false` answer means the server has begun
    // to die: nothing will ever adopt this child, so kill it here.
    let early_pid = crate::platform::mouse_inject::get_child_pid(&*child);
    // A shell nobody is using yet boots below the user's own work; it is put
    // back at the cold spawn class the moment it is handed out
    // (`foreground_shell`).
    if p.speculative {
        if let Some(pid) = early_pid {
            crate::platform::set_shell_priority(pid, true);
        }
    }
    if !crate::warm_pane_sync::inflight::record_pid(p.pane_id, early_pid) {
        if let Some(pid) = early_pid {
            crate::platform::process_kill::kill_pid_tree(pid);
        }
        let mut child = child;
        let _ = child.kill();
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "server is shutting down; spare killed on arrival",
        ));
    }
    drop(pair.slave);
    let scrollback = p.history_limit as u32;
    let mut parser = vt100::Parser::new(rows, cols, scrollback as usize);
    parser.screen_mut().set_allow_alternate_screen(p.allow_alternate_screen);
    let term: Arc<Mutex<vt100::Parser>> = Arc::new(Mutex::new(parser));
    let term_reader = term.clone();
    let data_version = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let dv_writer = data_version.clone();
    let cursor_shape = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(CURSOR_SHAPE_UNSET));
    let cs_writer = cursor_shape.clone();
    let bell_pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bell_writer = bell_pending.clone();
    let cpr_pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cpr_writer = cpr_pending.clone();
    let color_query_pending = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let cq_writer = color_query_pending.clone();
    let reader = pair.master
        .try_clone_reader()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("clone reader error: {e}")))?;
    let output_ring = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::<u8>::new()));
    let child_pid = early_pid;
    spawn_reader_thread(reader, term_reader, dv_writer, cs_writer, bell_writer, cpr_writer, cq_writer, output_ring.clone(), pane_id, child_pid);
    let mut pty_writer = spawn_pane_write_queue(pair.master.take_writer()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("take writer error: {e}")))?);
    conpty_preemptive_dsr_response(&mut *pty_writer);
    crate::pane::wire_resize_prime(&*pair.master, &*pty_writer);
    let now = std::time::Instant::now();
    // The phase breakdown is what showed the surge was serialised: `pty` stayed
    // flat while `proc` and its `wait` component climbed by one whole
    // CreateProcessW per concurrent spawn (#686).  `in CreateProcessW` is the
    // operating system's share of `proc`; see portable_pty::last_spawn_create_us
    // for why a surge has to be judged on what is left.
    crate::warm_trace!(
        "pool: spawned spare pane={} pid={:?} env_shim={} boot={} in {:.1}ms (pty {:.1}ms, proc {:.1}ms, console wait {:.1}ms, in CreateProcessW {:.1}ms)",
        pane_id,
        child_pid,
        p.env_shim,
        p.boot != BootCommand::DefaultShell,
        t0.elapsed().as_micros() as f64 / 1000.0,
        t_openpty.as_micros() as f64 / 1000.0,
        t_spawn.as_micros() as f64 / 1000.0,
        console_wait as f64 / 1000.0,
        os_create as f64 / 1000.0
    );
    Ok(crate::types::WarmPane { master: pair.master, writer: pty_writer, child, term, data_version, cursor_shape, bell_pending, cpr_pending, color_query_pending, child_pid, pane_id, rows, cols, output_ring, spawned_at: now, ready: false, last_dv: 0, last_change: now, trace_settled: false, ready_via_backstop: false, shows_text: false, text_after: None, measures_boot: p.speculative, trimmed: false, spawn_cwd, host_colors: p.host_colors.clone() })
}

pub fn split_active(app: &mut AppState, kind: LayoutKind) -> io::Result<()> {
    split_active_with_command(app, kind, None, None, None)
}

/// Create a new window with a raw command (program + args, no shell wrapping)
pub fn create_window_raw(pty_system: &dyn portable_pty::PtySystem, app: &mut AppState, raw_args: &[String]) -> io::Result<()> {
    // #607: same copy-mode ownership handover as create_window_with_env.
    let prev_pane = crate::copy_mode::active_pane_id(app);
    crate::copy_mode::park_mode_on_active_pane(app);
    let area = crate::resize_window::new_window_area(app);
    let rows = if area.height > 1 { area.height } else { 30 };
    let cols = if area.width > 1 { area.width } else { 120 };
    let size = PtySize { rows, cols, pixel_width: 0, pixel_height: 0 };
    let pair = pty_system
        .openpty(size)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("openpty error: {e}")))?;

    let mut shell_cmd = build_raw_command(raw_args);
    set_tmux_env(&mut shell_cmd, app.next_pane_id, app.control_port, app.socket_name.as_deref(), &app.session_name, app.claude_code_fix_tty, app.claude_code_force_interactive);
    set_host_colors_env(&mut shell_cmd, app.host_colors.as_ref());
    apply_user_environment(&mut shell_cmd, &app.environment);
    apply_env_removals(&mut shell_cmd, &app.env_scopes.child_removals(&app.environment));
    let child = pair
        .slave
        .spawn_command(shell_cmd)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("spawn shell error: {e}")))?;
    // Close the slave handle immediately – see create_window() comment.
    drop(pair.slave);

    let scrollback = app.history_limit;
    let mut parser = vt100::Parser::new(size.rows, size.cols, scrollback);
    parser.screen_mut().set_allow_alternate_screen(app.allow_alternate_screen);
    let term: Arc<Mutex<vt100::Parser>> = Arc::new(Mutex::new(parser));
    let term_reader = term.clone();
    let data_version = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let dv_writer = data_version.clone();
    let cursor_shape = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(CURSOR_SHAPE_UNSET));
    let cs_writer = cursor_shape.clone();
    let bell_pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bell_writer = bell_pending.clone();
    let cpr_pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cpr_writer = cpr_pending.clone();
    let color_query_pending = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let cq_writer = color_query_pending.clone();
    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("clone reader error: {e}")))?;

    let output_ring = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::<u8>::new()));
    let child_pid = crate::platform::mouse_inject::get_child_pid(&*child);
    spawn_reader_thread(reader, term_reader, dv_writer, cs_writer, bell_writer, cpr_writer, cq_writer, output_ring.clone(), app.next_pane_id, child_pid);

    let mut pty_writer = spawn_pane_write_queue(pair.master.take_writer()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("take writer error: {e}")))?);
    conpty_preemptive_dsr_response(&mut *pty_writer);
    crate::pane::wire_resize_prime(&*pair.master, &*pty_writer);
    let epoch = std::time::Instant::now() - Duration::from_secs(2);
    let raw_pane_id = app.next_pane_id;
    let pane = Pane { master: pair.master, writer: pty_writer, child, term, last_rows: size.rows, last_cols: size.cols, id: raw_pane_id, title: hostname_cached(), title_locked: false, child_pid, data_version, last_title_check: epoch, last_infer_title: epoch, dead: false, dead_info: None, last_text_input: None, last_special_key: None, vt_bridge_cache: None, vti_mode_cache: None, mouse_input_cache: None, win32_input_latched: false, input_off: false, scroll_fg_cache: None, mouse_proto_owner: None, wheel_auth: None, cursor_shape, bell_pending, cpr_pending, color_query_pending, copy_state: None, live_term: None, pane_style: None, pane_options: Default::default(), squelch_until: None, output_ring, spawned_at: Some(std::time::Instant::now()), start_command: start_command_raw_argv(raw_args), cwd_hint: None };
    app.next_pane_id += 1;
    let win_name = std::path::Path::new(&raw_args[0]).file_stem().and_then(|s| s.to_str()).unwrap_or(&raw_args[0]).to_string();
    app.windows.push(Window { root: Node::Leaf(pane), active_path: vec![], name: win_name, id: app.next_win_id, area: crate::resize_window::new_window_area(app), window_size: None, window_options: Default::default(), activity_flag: false, bell_flag: false, silence_flag: false, last_output_time: std::time::Instant::now(), last_seen_version: 0, manual_rename: false, layout_index: 0, pane_mru: vec![raw_pane_id], zoom_saved: None, linked_from: None, floating: Vec::new(), floating_focus: None });
    app.next_win_id += 1;
    crate::resize_window::note_window_created(app, app.next_win_id - 1);
    app.active_idx = app.windows.len() - 1;
    app.on_window_appended();
    crate::copy_mode::retarget_mode_to_active_pane(app, prev_pane);
    Ok(())
}

/// Minimum pane dimension (rows or cols) psmux will aim a NEW pane at, and the
/// floor used when no real rect is known yet.  A brand new pane wants room for
/// a prompt, so 2 is the target; it is a policy number, not a platform limit.
///
/// It must never be used to size a pane that already has a layout slot.  Doing
/// that is what broke #644: a slot one row tall got a two row screen, so the
/// pane the client had one row for reported `pane_height` 2, the renderer took
/// it for an oversized preview, and it painted the screen's blank second row
/// into the only row on offer.  `MIN_PTY_DIM` is the floor for that case.
pub const MIN_PANE_DIM: u16 = 2;

/// Hard floor for a pseudoconsole HEIGHT.
///
/// tmux's own limit is `PANE_MINIMUM 1` (tmux.h:110) and a one row pane is
/// legal there, painted like any other.  ConPTY agrees for rows:
/// `CreatePseudoConsole` with a height of 1 starts a child that renders
/// normally, and a pane squeezed to one row and grown back keeps echoing
/// (measured 2026-09-12 with wide glyphs in the buffer and erase sequences
/// written at one row).  So a pane is sized to the slot the layout gave it and
/// only zero rows is refused.
pub const MIN_PTY_DIM: u16 = 1;

/// Hard floor for a pseudoconsole WIDTH, and the narrowest cell the layout will
/// hand out on the horizontal axis.
///
/// This one is NOT tmux's 1, and the difference is measured, not assumed.  A
/// pseudoconsole resized to one column while its buffer holds a double width
/// glyph (CJK, or a VS16 emoji) never recovers: after growing back to 31
/// columns the child repaints its prompt and then stops echoing input for good,
/// with the shell process still alive.  pwsh and cmd.exe behave the same, so it
/// is conhost, not the shell.  Plain ASCII at one column survives the same
/// sequence, and one ROW with the same glyphs survives too, which is why only
/// the width has a floor of two.  `tests/test_issue534_shrink_wide_erase.ps1`
/// is the end to end proof: it squeezes a wide glyph pane to the minimum, erases
/// over it, grows it back and expects an echo.  The floor is applied in
/// `split_with_gaps` so the CELL is never one column either, keeping
/// `pane_width` equal to the slot width (#644's invariant).
pub const MIN_PTY_COLS: u16 = 2;

/// Minimum rows for a split to be allowed — each resulting pane needs at
/// least this many rows to run a shell prompt.
const MIN_SPLIT_ROWS: u16 = 2;
/// Minimum cols for a split to be allowed.
const MIN_SPLIT_COLS: u16 = 10;

pub fn split_active_with_command(app: &mut AppState, kind: LayoutKind, command: Option<&str>, pty_system_ref: Option<&dyn portable_pty::PtySystem>, start_dir: Option<&str>) -> io::Result<()> {
    split_active_with_env(app, kind, command, pty_system_ref, start_dir, &[])
}

/// The PATH a new pane inherits when no `-e` sets it: the session's
/// `set-environment PATH` if there is one, else the server's own (the merged
/// global view, see environ.rs), and None when PATH is removed or hidden.
pub fn inherited_path(app: &AppState) -> Option<String> {
    let is_path = |k: &String| k.eq_ignore_ascii_case("PATH");
    if app.env_scopes.child_removals(&app.environment).iter().any(is_path) {
        return None;
    }
    if let Some((_, v)) = app.environment.iter().find(|(k, _)| is_path(k)) {
        return Some(v.clone());
    }
    std::env::var_os("PATH").map(|v| v.to_string_lossy().into_owned())
}

/// `extra_env` without a PATH entry whose value is the one the pane inherits
/// anyway (`inherited`).
///
/// A one-shot CLI sends its own PATH with every spawning command (#829, tmux
/// spawn.c gives an unattached client's PATH to the new pane). When it is the
/// same PATH the pane would get, setting it again changes nothing, but any
/// `-e` makes a pane skip the warm pool, whose spare shells were started with
/// the server's environment. Dropping the no-op entry keeps the pool fast in
/// the common case; a PATH that differs stays and forces a cold spawn, since a
/// running spare cannot have its environment changed.
pub fn client_path_override(extra_env: &[(String, String)], inherited: Option<&str>) -> Vec<(String, String)> {
    extra_env
        .iter()
        .filter(|(k, v)| !(k.eq_ignore_ascii_case("PATH") && Some(v.as_str()) == inherited))
        .cloned()
        .collect()
}

/// Where a split puts its new pane: `-l` and `-b` of split-window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SplitPlacement {
    /// `-l`: (cells, false) or (percent of the pane being split, true).
    pub size: Option<(u16, bool)>,
    /// `-b`: the new pane goes top/left of the pane it splits.
    pub before: bool,
    /// `-f`: the new pane spans the whole window (SPAWN_FULLSIZE).
    pub full: bool,
    /// `-k` (`Some(None)`) or `-m message` (`Some(Some(message))`): the new
    /// pane stays when its program exits until a key is typed in it, with
    /// `message` as its remain-on-exit-format (cmd-split-window.c:256-262).
    pub keep: Option<Option<String>>,
}

/// split-window `-k` / `-m`, on the pane the split just made and focused:
/// its own remain-on-exit is `key`, and `-m` sets its remain-on-exit-format
/// (cmd-split-window.c:256-262).
pub fn apply_split_keep(app: &mut AppState, keep: &Option<Option<String>>) {
    let Some(message) = keep else { return };
    let win = &mut app.windows[app.active_idx];
    let Some(p) = active_pane_mut(&mut win.root, &win.active_path) else { return };
    p.pane_options.insert("remain-on-exit".to_string(), "key".to_string());
    if let Some(message) = message {
        p.pane_options.insert("remain-on-exit-format".to_string(), message.clone());
    }
}

/// Put `new_leaf` into the active window beside its active pane, with tmux's
/// layout_split_pane geometry (`crate::tree::split_leaf_tmux`), and focus it.
fn insert_split_leaf(app: &mut AppState, kind: LayoutKind, new_leaf: Node, placement: SplitPlacement) {
    let fallback = app.last_window_area;
    let win = &mut app.windows[app.active_idx];
    let area = if win.area.width > 0 && win.area.height > 0 { win.area } else { fallback };
    let path = win.active_path.clone();
    let new_path = if placement.full {
        Some(crate::tree::split_full_tmux(&mut win.root, area, kind, new_leaf, placement.size, placement.before))
    } else {
        crate::tree::split_leaf_tmux(&mut win.root, &path, area, kind, new_leaf, placement.size, placement.before)
    };
    if let Some(new_path) = new_path {
        win.active_path = new_path;
    }
}

/// `split_active_with_command` plus per-pane environment from
/// `split-window -e KEY=VALUE` (tmux parity, issue #489).
pub fn split_active_with_env(app: &mut AppState, kind: LayoutKind, command: Option<&str>, pty_system_ref: Option<&dyn portable_pty::PtySystem>, start_dir: Option<&str>, extra_env: &[(String, String)]) -> io::Result<()> {
    split_active_placed(app, kind, command, pty_system_ref, start_dir, extra_env, SplitPlacement::default())
}

/// `split_active_with_env` with split-window's `-l` and `-b`.
pub fn split_active_placed(app: &mut AppState, kind: LayoutKind, command: Option<&str>, pty_system_ref: Option<&dyn portable_pty::PtySystem>, start_dir: Option<&str>, extra_env: &[(String, String)], placement: SplitPlacement) -> io::Result<()> {
    // A caller's PATH that the pane inherits anyway changes nothing (#829):
    // drop it so the warm pool below stays usable.
    let extra_env_kept = client_path_override(extra_env, inherited_path(app).as_deref());
    let extra_env = extra_env_kept.as_slice();
    // #607: the split's new pane becomes the active one.  Park the copy mode
    // on the pane it was entered in first, then let the new pane adopt its
    // own (none), so the split does not open in copy mode and the pane the
    // user was reading does not silently leave it.
    let prev_pane = crate::copy_mode::active_pane_id(app);
    crate::copy_mode::park_mode_on_active_pane(app);
    // ── Guard: refuse split if the active pane is too small ──────────
    // After splitting, each half gets roughly (dim / 2) - 1 (for the divider).
    // If that would be below MIN_PANE_DIM, deny the split to avoid crashing
    // the child process (ConPTY cannot function below ~2 rows or cols).
    {
        let win = &app.windows[app.active_idx];
        if let Some(p) = crate::tree::active_pane(&win.root, &win.active_path) {
            let (cur_rows, cur_cols) = (p.last_rows, p.last_cols);
            match kind {
                LayoutKind::Vertical => {
                    // Splitting vertically divides height; need room for 2 panes + 1 divider
                    if cur_rows < MIN_SPLIT_ROWS * 2 + 1 {
                        return Err(io::Error::new(io::ErrorKind::Other,
                            format!("pane too small to split vertically ({cur_rows} rows, need {})", MIN_SPLIT_ROWS * 2 + 1)));
                    }
                }
                LayoutKind::Horizontal => {
                    // Splitting horizontally divides width; need room for 2 panes + 1 divider
                    if cur_cols < MIN_SPLIT_COLS * 2 + 1 {
                        return Err(io::Error::new(io::ErrorKind::Other,
                            format!("pane too small to split horizontally ({cur_cols} cols, need {})", MIN_SPLIT_COLS * 2 + 1)));
                    }
                }
            }
        }
    }

    // Reuse provided PTY system or create one as fallback
    let owned_pty;
    let pty_system: &dyn portable_pty::PtySystem = if let Some(ps) = pty_system_ref {
        ps
    } else {
        owned_pty = native_pty_system();
        &*owned_pty
    };
    // Compute target pane size from the *active pane's* actual dimensions,
    // not the full window area — ensures we don't over-estimate and then
    // immediately resize to a tiny rect.
    let (pane_rows, pane_cols) = {
        let win = &app.windows[app.active_idx];
        if let Some(p) = crate::tree::active_pane(&win.root, &win.active_path) {
            (p.last_rows, p.last_cols)
        } else {
            let area = app.last_window_area;
            (if area.height > 1 { area.height } else { 30 }, if area.width > 1 { area.width } else { 120 })
        }
    };
    let (rows, cols) = match kind {
        LayoutKind::Vertical => {
            let half = (pane_rows.saturating_sub(1)) / 2; // subtract 1 for divider
            (half.max(MIN_PANE_DIM), pane_cols.max(MIN_PANE_DIM))
        }
        LayoutKind::Horizontal => {
            let half = (pane_cols.saturating_sub(1)) / 2;
            (pane_rows.max(MIN_PANE_DIM), half.max(MIN_PANE_DIM))
        }
    };
    let size = PtySize { rows, cols, pixel_width: 0, pixel_height: 0 };

    // ── Fast path: transplant warm pane for default-shell splits ─────
    // The warm pane has its shell already loaded (~470ms for pwsh).  Even
    // though its ConPTY was created at full-window size, resizing to the
    // split dimensions only costs a ConPTY repaint (~10-50ms) vs a full
    // cold spawn (~500ms).  Net result: split feels nearly instant.
    // A `-c <dir>` is honoured by re-homing the transplanted shell (below), so
    // the warm pane is used even when start_dir is set (#107).
    //
    // Gated on `!default_shell_needs_fresh_eval(...)` — see the matching
    // comment in `create_window` for why only a *dynamic* default-command
    // (format-variable-bearing) must bypass the transplant and cold-spawn
    // instead; a static custom default-shell is safe to transplant.
    // A warm pane's shell is already running, so `-e` vars can no longer be
    // injected into its environment — bypass the transplant when -e is used.
    let warm_eligible = command.is_none() && extra_env.is_empty() && !default_shell_needs_fresh_eval(&app.default_shell);
    // A ready spare if there is one, else the oldest warming spare, else
    // nothing and a cold spawn below. See `WarmPool::claim`.
    let (mut claimed, mut was_ready) = if warm_eligible { app.warm_pane.claim() } else { (None, false) };
    if warm_eligible && claimed.is_none() {
        // Empty, but refills are already on their way. See `await_inflight_spare`.
        let (c, r) = await_inflight_spare(app, WARM_INFLIGHT_WAIT);
        claimed = c;
        was_ready = r;
    }
    if warm_eligible {
        app.pool_trickle = false;
        app.warm_pane.note_claim(was_ready);
        raise_spares_if_surging(app);
        if !was_ready {
            crate::warm_trace!(
                "claim(split): NO READY SPARE (depth={} got_warming={}) -- surging",
                app.warm_pane.len(),
                claimed.is_some()
            );
        }
        schedule_warm_refill(app);
    }
    // Cold path below: see `cold_spawn_pane_id`.
    let cold_id = if claimed.is_none() { Some(cold_spawn_pane_id(app)) } else { None };
    if let Some(mut wp) = claimed {
        crate::warm_trace!(
            "claim(split): pane={} spare_age={:.1}ms pool_left={} ready_left={} took={} last=\"{}\" inflight={} pool=[{}]",
            wp.pane_id,
            wp.spawned_at.elapsed().as_micros() as f64 / 1000.0,
            app.warm_pane.len(),
            app.warm_pane.ready_len(),
            wp.trace_token(std::time::Instant::now()),
            wp.trace_last_line(),
            app.warm_pane.inflight,
            app.warm_pane.trace_tokens()
        );
        let need_resize = rows != wp.rows || cols != wp.cols;
        crate::warm_trace!("claim: transplant pane={} spare={}x{} target={}x{} need_resize={}", wp.pane_id, wp.cols, wp.rows, cols, rows, need_resize);
        // #450: never transplant a spare whose shell died in the pool —
        // see the matching gate in create_window.  Fall through to the
        // cold-spawn path below instead.
        let mut live = warm_pane_is_live(&mut wp);
        if live && need_resize {
            let sz = PtySize { rows, cols, pixel_width: 0, pixel_height: 0 };
            live = wp.master.resize(sz).is_ok();
        }
        if live {
            // Same consume-time reconciliation as create_window — see
            // warm_pane_sync::reconcile_consumed_parser.
            if let Ok(mut parser) = wp.term.lock() {
                if need_resize {
                    parser.screen_mut().set_size(rows, cols);
                }
                crate::warm_pane_sync::reconcile_consumed_parser(&mut parser, app);
            }
            let spare_cwd = wp.spawn_cwd.take();
            let epoch = std::time::Instant::now() - Duration::from_secs(2);
            let new_pane_id = wp.pane_id;
            let mut new_pane = Pane { master: wp.master, writer: wp.writer, child: wp.child, term: wp.term, last_rows: rows, last_cols: cols, id: new_pane_id, title: hostname_cached(), title_locked: false, child_pid: wp.child_pid, data_version: wp.data_version, last_title_check: epoch, last_infer_title: epoch, dead: false, dead_info: None, last_text_input: None, last_special_key: None, vt_bridge_cache: None, vti_mode_cache: None, mouse_input_cache: None, win32_input_latched: false, input_off: false, scroll_fg_cache: None, mouse_proto_owner: None, wheel_auth: None, cursor_shape: wp.cursor_shape, bell_pending: wp.bell_pending, cpr_pending: wp.cpr_pending, color_query_pending: wp.color_query_pending, copy_state: None, live_term: None, pane_style: None, pane_options: Default::default(), squelch_until: None, output_ring: wp.output_ring, spawned_at: Some(std::time::Instant::now()), start_command: String::new(), cwd_hint: None };
            foreground_claimed(app, &new_pane, was_ready);
            // Honour `-c <dir>`: silently re-home the transplanted warm shell,
            // in the dialect that shell speaks (#600), unless it was started in
            // that directory (spare_needs_rehome).
            if let Some(dir) = start_dir.filter(|d| spare_needs_rehome(spare_cwd.as_deref(), d)) {
                let syntax = rehome_syntax_for_shell(&app.default_shell);
                silent_rehome(&mut new_pane, dir, syntax);
            }
            let new_leaf = Node::Leaf(new_pane);
            insert_split_leaf(app, kind, new_leaf, placement);
            let win = &mut app.windows[app.active_idx];
            // Add new pane to MRU (most recent)
            crate::tree::touch_mru(&mut win.pane_mru, new_pane_id);
            crate::copy_mode::retarget_mode_to_active_pane(app, prev_pane);
            return Ok(());
        }
        // Dead spare: make sure the corpse is fully gone, then cold-spawn.
        wp.child.kill().ok();
    }

    // ── Normal path: cold-spawn a new ConPTY + shell ────────────────
    let split_pane_id = cold_id.unwrap_or(app.next_pane_id);
    let pair = pty_system.openpty(size).map_err(|e| io::Error::new(io::ErrorKind::Other, format!("openpty error: {e}")))?;
    // When no explicit command is given, use the configured default-shell.
    // Expand format variables like #{pane_current_path} at spawn time (#111).
    let expanded_shell = crate::format::expand_format(&app.default_shell, app);
    let mut shell_cmd = if command.is_some() {
        build_command_in(command, command_shell_for(&expanded_shell).as_deref(), app.env_shim, app.allow_predictions)
    } else if !expanded_shell.is_empty() {
        build_default_shell(&expanded_shell, app.env_shim, app.allow_predictions)
    } else {
        build_command(None, app.env_shim, app.allow_predictions)
    };
    // Override CWD if -c start_dir was specified. Route it through
    // usable_start_dir so a UNC or since-deleted directory falls back to home
    // instead of killing the pane shell at spawn time — see that function for
    // why this belongs here rather than in each caller.
    if let Some(dir) = start_dir {
        if let Some(usable) = crate::util::usable_start_dir(dir) {
            shell_cmd.cwd(usable);
        }
    }
    set_tmux_env(&mut shell_cmd, split_pane_id, app.control_port, app.socket_name.as_deref(), &app.session_name, app.claude_code_fix_tty, app.claude_code_force_interactive);
    set_host_colors_env(&mut shell_cmd, app.host_colors.as_ref());
    apply_user_environment(&mut shell_cmd, &app.environment);
    apply_env_removals(&mut shell_cmd, &app.env_scopes.child_removals(&app.environment));
    // split-window -e KEY=VALUE (#489): pane-scoped env, applied last so it
    // overrides the session environment, matching tmux.
    for (k, v) in extra_env { shell_cmd.env(k, v); }
    // The command's own `cd`/`env` run inside sh after all of that (#1077).
    apply_launch_overrides(&mut shell_cmd, command);
    let child = pair.slave.spawn_command(shell_cmd).map_err(|e| io::Error::new(io::ErrorKind::Other, format!("spawn shell error: {e}")))?;
    // Close the slave handle immediately – see create_window() comment.
    drop(pair.slave);
    let mut parser = vt100::Parser::new(size.rows, size.cols, app.history_limit);
    parser.screen_mut().set_allow_alternate_screen(app.allow_alternate_screen);
    let term: Arc<Mutex<vt100::Parser>> = Arc::new(Mutex::new(parser));
    let term_reader = term.clone();
    let reader = pair.master.try_clone_reader().map_err(|e| io::Error::new(io::ErrorKind::Other, format!("clone reader error: {e}")))?;
    let data_version = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let dv_writer = data_version.clone();
    let cursor_shape = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(CURSOR_SHAPE_UNSET));
    let cs_writer = cursor_shape.clone();
    let bell_pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bell_writer = bell_pending.clone();
    let cpr_pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cpr_writer = cpr_pending.clone();
    let color_query_pending = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let cq_writer = color_query_pending.clone();
    let output_ring = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::<u8>::new()));
    let child_pid = crate::platform::mouse_inject::get_child_pid(&*child);
    spawn_reader_thread(reader, term_reader, dv_writer, cs_writer, bell_writer, cpr_writer, cq_writer, output_ring.clone(), split_pane_id, child_pid);
    // Queued like every other pane (78cebea missed this cold split path), so a
    // paste or keys into a split that was given a command never write the
    // pipe from the server thread.
    let mut pty_writer = spawn_pane_write_queue(pair.master.take_writer()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("take writer error: {e}")))?);
    conpty_preemptive_dsr_response(&mut *pty_writer);
    crate::pane::wire_resize_prime(&*pair.master, &*pty_writer);
    let epoch = std::time::Instant::now() - Duration::from_secs(2);
    let new_pane = Pane { master: pair.master, writer: pty_writer, child, term, last_rows: size.rows, last_cols: size.cols, id: split_pane_id, title: hostname_cached(), title_locked: false, child_pid, data_version, last_title_check: epoch, last_infer_title: epoch, dead: false, dead_info: None, last_text_input: None, last_special_key: None, vt_bridge_cache: None, vti_mode_cache: None, mouse_input_cache: None, win32_input_latched: false, input_off: false, scroll_fg_cache: None, mouse_proto_owner: None, wheel_auth: None, cursor_shape, bell_pending, cpr_pending, color_query_pending, copy_state: None, live_term: None, pane_style: None, pane_options: Default::default(), squelch_until: None, output_ring, spawned_at: Some(std::time::Instant::now()), start_command: start_command_raw(command), cwd_hint: None };
    if split_pane_id == app.next_pane_id {
        app.next_pane_id += 1;
    }
    if !warm_eligible {
        hold_pool_for_cold_pane(app, &new_pane);
    }
    let new_leaf = Node::Leaf(new_pane);
    insert_split_leaf(app, kind, new_leaf, placement);
    let win = &mut app.windows[app.active_idx];
    // Add new pane to MRU (most recent)
    crate::tree::touch_mru(&mut win.pane_mru, split_pane_id);
    crate::copy_mode::retarget_mode_to_active_pane(app, prev_pane);
    Ok(())
}

fn kill_pane_at_path(win: &mut Window, path: &Vec<usize>) {
    // Get the ID of the pane being killed (for MRU removal)
    let killed_id = crate::tree::get_active_pane_id(&win.root, path);
    // Collect ordered pane IDs before kill for prev-by-index fallback (#71).
    let ordered_ids_before = crate::tree::collect_pane_ids(&win.root);
    // The window's last pane cannot be cut out of the tree; the reaper closes
    // it and the window once its process is gone. tmux kills the window then
    // whatever remain-on-exit says (server-fn.c:221-236 at 3.8,
    // server_kill_pane), so turn the pane's own value off and hand a pane
    // that is already dead back to the reaper. Under `on` the window used to
    // stay with a dead pane in it.
    let last_pane = matches!(win.root, Node::Leaf(_));
    // remove_node() doesn't call kill_node() when the root is a single Leaf,
    // so the last pane's tree is killed here, and its node stays for the
    // reaper. Any other pane is cut out below and kill_node() kills its tree
    // on the pane kill worker. Killing it here as well cost the server loop a
    // second tree kill: three process snapshot walks per kill-pane.
    if last_pane {
        if let Some(p) = active_pane_mut(&mut win.root, path) {
            p.pane_options.insert("remain-on-exit".to_string(), "off".to_string());
            p.dead = false;
            crate::platform::process_kill::kill_process_tree(&mut p.child);
        }
    }
    // In cells, so the neighbour gets exactly the dead pane's cells.
    crate::tree::normalize_window_sizes(win);
    kill_leaf(&mut win.root, path);
    // Remove killed pane from MRU
    if let Some(kid) = killed_id {
        crate::tree::remove_from_mru(&mut win.pane_mru, kid);
    }
    // Focus the most recently used remaining pane (tmux parity #71).
    // Walk the MRU list and pick the first pane that still exists.
    let mru_target = win.pane_mru.iter()
        .find_map(|&id| crate::tree::find_path_by_id(&win.root, id));
    // Fallback when MRU is empty (all remaining panes unvisited):
    // tmux picks previous pane by pane_index, or next if no previous.
    let fallback = || {
        if let Some(kid) = killed_id {
            let pos = ordered_ids_before.iter().position(|&id| id == kid);
            if let Some(pos) = pos {
                // Try previous by index first, then next
                let prev_id = if pos > 0 { Some(ordered_ids_before[pos - 1]) } else { None };
                let next_id = ordered_ids_before.get(pos + 1).copied();
                let candidate = prev_id.or(next_id);
                if let Some(cid) = candidate {
                    if let Some(path) = crate::tree::find_path_by_id(&win.root, cid) {
                        return path;
                    }
                }
            }
        }
        crate::tree::first_leaf_path(&win.root)
    };
    win.active_path = mru_target.unwrap_or_else(fallback);
}

pub fn kill_active_pane(app: &mut AppState) -> io::Result<()> {
    // #607: the survivor must land in ITS OWN mode, not in the dead pane's.
    let prev_pane = crate::copy_mode::active_pane_id(app);
    let win = &mut app.windows[app.active_idx];
    let active_path = win.active_path.clone();
    kill_pane_at_path(win, &active_path);
    crate::copy_mode::retarget_mode_to_active_pane(app, prev_pane);
    Ok(())
}

pub fn kill_pane_by_id(app: &mut AppState, pane_id: usize) -> io::Result<()> {
    // #607: same as kill_active_pane.  `retarget` is a no-op when the active
    // pane did not move (killing a pane in another window), so the live copy
    // cursor of a pane that keeps focus is never clobbered by its parked copy.
    let prev_pane = crate::copy_mode::active_pane_id(app);
    let restore_idx = app.active_idx;
    let restore_path = app.windows[restore_idx].active_path.clone();
    let restore_pane_id = crate::tree::get_active_pane_id(&app.windows[restore_idx].root, &restore_path);

    let target = app.windows.iter().enumerate().find_map(|(wi, win)| {
        crate::tree::find_path_by_id(&win.root, pane_id).map(|path| (wi, path))
    });

    let Some((target_idx, target_path)) = target else {
        return Ok(());
    };

    {
        let win = &mut app.windows[target_idx];
        kill_pane_at_path(win, &target_path);
    }

    // Only restore focus when the killed pane was in a DIFFERENT window.
    // For same-window kills, kill_pane_at_path already set the correct
    // MRU-based focus.  The old restore logic used path_exists() which
    // can succeed on stale indices that now point to a different pane
    // after tree restructuring (issue #140).
    if restore_idx < app.windows.len() && target_idx != restore_idx {
        app.active_idx = restore_idx;
        let restore_win = &mut app.windows[restore_idx];
        let resolved_restore_path = restore_pane_id
            .and_then(|id| crate::tree::find_path_by_id(&restore_win.root, id))
            .unwrap_or_else(|| crate::tree::first_leaf_path(&restore_win.root));
        restore_win.active_path = resolved_restore_path;
    }

    crate::copy_mode::retarget_mode_to_active_pane(app, prev_pane);
    Ok(())
}

/// Kill every pane of window `win_idx` but `keep`, as tmux's `kill-pane -a`
/// (cmd-kill-pane.c:72-93, cmd_kill_pane_all): the window is unzoomed first
/// and a one-pane window is left alone (#964). Floats count as panes of the
/// window (#767), so they go too. A floating `keep` closes the other floats
/// only: the tiled tree cannot be emptied. Returns how many panes went.
pub fn kill_panes_except(app: &mut AppState, win_idx: usize, keep: usize) -> usize {
    kill_panes_except_sparing(app, win_idx, keep, &[])
}

/// The panes of window `win_idx` other than `keep` that `kill-pane -a -f
/// <filter>` leaves alone: those whose filter expands false for them
/// (cmd-kill-pane.c:96-115, cmd_kill_pane_filter, format_true). No filter
/// spares none.
pub fn kill_pane_filter_spares(app: &AppState, win_idx: usize, keep: usize, filter: Option<&str>) -> Vec<usize> {
    let (Some(filter), Some(win)) = (filter, app.windows.get(win_idx)) else { return Vec::new() };
    crate::tree::collect_pane_ids(&win.root).into_iter()
        .chain(win.floating.iter().map(|fp| fp.id))
        .filter(|&id| id != keep)
        .filter(|&id| !crate::format::format_truthy(&crate::format::expand_format_for_pane_by_id(filter, app, id)))
        .collect()
}

/// [`kill_panes_except`] that also leaves the panes in `spare` alone (the
/// ones `kill-pane -a -f` filtered out). A spared pane that was active stays
/// active, as tmux changes the active pane only when it removes it.
pub fn kill_panes_except_sparing(app: &mut AppState, win_idx: usize, keep: usize, spare: &[usize]) -> usize {
    let Some(win) = app.windows.get(win_idx) else { return 0 };
    let keep_is_float = win.floating.iter().any(|fp| fp.id == keep);
    if !keep_is_float && crate::tree::find_path_by_id(&win.root, keep).is_none() {
        return 0;
    }
    let prev_pane = crate::copy_mode::active_pane_id(app);
    let win = &mut app.windows[win_idx];
    let unzoomed = win.zoom_saved.is_some();
    // server_unzoom_window: the saved sizes go back before the tree changes.
    if let Some(saved) = win.zoom_saved.take() {
        for (p, sz) in saved.into_iter() {
            if let Some(Node::Split { sizes, .. }) = crate::tree::get_split_mut(&mut win.root, &p) { *sizes = sz; }
        }
    }
    let focused = win.floating_focus.and_then(|f| win.floating.get(f)).map(|fp| fp.id);
    let prev_tiled_active = crate::tree::get_active_pane_id(&win.root, &win.active_path);
    let mut killed = 0;
    for mut fp in std::mem::take(&mut win.floating) {
        if fp.id == keep || spare.contains(&fp.id) {
            win.floating.push(fp);
        } else {
            // The whole tree, as a tiled pane's goes (kill_pane_at_path):
            // child.kill() left the shell's descendants running.
            crate::platform::process_kill::kill_process_tree(&mut fp.pane.child);
            killed += 1;
        }
    }
    win.floating_focus = focused.and_then(|id| win.floating.iter().position(|fp| fp.id == id));
    if !keep_is_float {
        for id in crate::tree::collect_pane_ids(&win.root) {
            if id == keep || spare.contains(&id) {
                continue;
            }
            if let Some(path) = crate::tree::find_path_by_id(&win.root, id) {
                kill_pane_at_path(win, &path);
                killed += 1;
            }
        }
        // A spared active pane stays active; otherwise `keep` takes over.
        if let Some(path) = prev_tiled_active.and_then(|id| crate::tree::find_path_by_id(&win.root, id))
            .or_else(|| crate::tree::find_path_by_id(&win.root, keep))
        {
            win.active_path = path;
        }
    }
    crate::copy_mode::retarget_mode_to_active_pane(app, prev_pane);
    // The window's own PTYs take their new cells, current window or not
    // (resize_all_panes resizes the current one only). An unzoom alone
    // changes their sizes too.
    if killed > 0 || unzoomed {
        let area = app.windows[win_idx].area;
        crate::tree::resize_window_panes(app, win_idx, area);
    }
    killed
}

pub fn detect_shell() -> CommandBuilder {
    build_command(None, false, false)
}

/// Issue #167 escape hatch.  When the user sets `PSMUX_BARE_ENV=1`, replace
/// the inherited environment block on `builder` with the minimum set Windows
/// needs to launch a working pwsh process.  Useful when the parent's
/// environment is the cause of `CreateProcessW err 87` (e.g. Microsoft-account
/// profiles where OneDrive + WindowsApps inflate the env block close to
/// Windows's 32 KB hard limit, or where a single env var contains content
/// that the OS rejects).
///
/// Returns `true` when the bare-env path was taken (so callers can log).
/// Idempotent: calling it twice is safe.
pub fn apply_bare_env_if_set(builder: &mut CommandBuilder) -> bool {
    let on = std::env::var("PSMUX_BARE_ENV")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if !on {
        return false;
    }
    builder.env_clear();
    // Re-add only what is genuinely required for a usable shell.  Anything
    // missing here is something the user explicitly opted out of by
    // setting PSMUX_BARE_ENV — psmux itself will fill in TERM/COLORTERM/
    // PSMUX_SESSION/TMUX afterwards via build_command + set_tmux_env.
    for key in [
        "SYSTEMROOT", "SYSTEMDRIVE", "WINDIR",
        "USERPROFILE", "USERNAME", "HOMEDRIVE", "HOMEPATH",
        "COMPUTERNAME", "COMSPEC", "PATH", "PATHEXT",
        "TEMP", "TMP",
        "PROCESSOR_ARCHITECTURE",
    ] {
        if let Ok(v) = std::env::var(key) {
            builder.env(key, v);
        }
    }
    true
}

/// Hand the real terminal's colors down to a child that psmux itself will draw.
///
/// A psmux client started in a pane or popup cannot ask its terminal what the
/// colors are, because its terminal is psmux and the reply would arrive as
/// injected console input long after the client stopped draining
/// (`platform::query_host_terminal_colors`).  Planting the parent's already
/// known values here keeps the nested client's palette correct with no query on
/// the wire.  Clearing the variable when the parent knows nothing is what stops
/// a stale palette from outliving the terminal it was measured on.
pub fn set_host_colors_env(builder: &mut CommandBuilder, host_colors: Option<&crate::types::HostColors>) {
    match host_colors {
        Some(hc) if hc.has_any() || hc.dark.is_some() => {
            builder.env("PSMUX_HOST_COLORS", hc.to_spec());
        }
        _ => builder.env_remove("PSMUX_HOST_COLORS"),
    }
}

/// The `$TMUX` this server gives its children, panes and jobs alike.
///
/// Format compatible with tmux: <socket_path>,<pid>,<session_idx>. The first
/// field names the namespace and, for a `-S` server, is the exact path, so
/// `-S "${TMUX%%,*}"` from the child reaches this server again.
pub fn tmux_env_value(control_port: Option<u16>, socket_name: Option<&str>) -> String {
    format!("{},{},0", crate::socket_path::server_tmux_env_path(socket_name), control_port.unwrap_or(0))
}

/// Set TMUX, TMUX_PANE, and PSMUX_SESSION environment variables on a CommandBuilder.
/// TMUX format: /tmp/psmux-{server_pid}/{socket_name},{port},0, or
/// {-S path},{port},0 for a server started with `-S` (#730)
/// TMUX_PANE format: %{pane_id}
/// PSMUX_SESSION: actual session name (for Claude Code / tool detection),
/// also listed in WSLENV so a WSL shell in the pane sees it
/// The socket_name component encodes the -L namespace for child process resolution.
pub fn set_tmux_env(builder: &mut CommandBuilder, pane_id: usize, control_port: Option<u16>, socket_name: Option<&str>, session_name: &str, fix_tty: bool, _force_interactive: bool) {
    builder.env("TMUX", tmux_env_value(control_port, socket_name));
    // The path that told this server who it is must not leak into the pane.
    builder.env_remove(crate::socket_path::SOCKET_PATH_ENV);
    builder.env("TMUX_PANE", format!("%{}", pane_id));
    // Override the placeholder "1" from build_command/build_default_shell with the
    // real session name.  Tools like Claude Code can use PSMUX_SESSION for explicit
    // psmux detection (e.g. `if (process.env.PSMUX_SESSION) return 'psmux'`).
    builder.env("PSMUX_SESSION", session_name);
    // WSL hands a Windows variable to a Linux process only when WSLENV names
    // it, so a `wsl` pane (or `wsl` typed in a pwsh pane) had no PSMUX_SESSION
    // and a tool there could not tell it was in a psmux pane.  A Windows
    // program started from that Linux shell already had it (measured: a
    // `psmux.exe` from there met the nested session guard before this change),
    // so only the Windows to Linux side was missing.
    let wslenv = wslenv_with_name(builder.get_env("WSLENV").and_then(|v| v.to_str()), "PSMUX_SESSION");
    builder.env("WSLENV", wslenv);
    // This child IS a window pane, so it must never inherit the popup marker a
    // server started from inside a popup would still be carrying (#537).
    builder.env_remove(crate::util::POPUP_CHILD_ENV);
    // Prevent MSYS2/Git-Bash from path-mangling the TMUX value (which starts
    // with /tmp/ and would be rewritten to a Windows path otherwise).
    builder.env("MSYS2_ENV_CONV_EXCL", "TMUX");

    // ── Claude Code workarounds (removable once upstream fixes land) ──
    //
    // claude-code-fix-tty (set -g claude-code-fix-tty on/off):
    //   Early Claude Code standalone binaries (v2.1.71) ignored `teammateMode`
    //   from settings.json, so psmux injects `--teammate-mode tmux` via the
    //   PowerShell env-shim `claude` wrapper.  Since psmux#399 (comment
    //   5041988743) the wrapper only injects when the user has NOT configured
    //   teammateMode in any settings.json Claude Code reads, because CLI flags
    //   outrank settings and blind injection silently overrode an explicit
    //   user choice.  Disable with: set -g claude-code-fix-tty off
    //
    // Agent teams: the standalone binary gates the entire teammate tool-set
    // (spawnTeam, spawnTeammate, …) behind
    //   T8(): LA(process.env.CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS) || --agent-teams
    // Without it Claude always falls back to the in-process "Agent" tool, so
    // psmux defaults it to 1.  It is part of the same Claude Code integration,
    // so the same option turns it off, and a value the pane already inherits
    // (the server environment or set-environment) is the user's own and is
    // kept as is (#805).
    if fix_tty {
        builder.env("PSMUX_CLAUDE_TEAMMATE_MODE", "tmux");
        if builder.get_env("CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS").is_none() {
            builder.env("CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS", "1");
        }
    }

}

/// `existing` (a WSLENV value) with `name` appended unless it already lists it.
///
/// WSLENV is a colon separated list of names, each optionally followed by
/// `/` and flags (`/p`, `/l`, `/u`, `/w`).  A name already listed keeps the
/// flags it has, since those are the user's choice.  Names are compared
/// ignoring case, as Windows treats environment names.  Empty entries, such as
/// the trailing colon Windows Terminal leaves in `WT_SESSION:WT_PROFILE_ID:`,
/// are kept as they are.
pub fn wslenv_with_name(existing: Option<&str>, name: &str) -> String {
    let existing = existing.unwrap_or("");
    let listed = existing.split(':').any(|entry| {
        let entry_name = entry.split('/').next().unwrap_or("");
        entry_name.eq_ignore_ascii_case(name)
    });
    if listed {
        existing.to_string()
    } else if existing.is_empty() || existing.ends_with(':') {
        format!("{existing}{name}")
    } else {
        format!("{existing}:{name}")
    }
}

/// Apply user-defined environment variables (from set-environment -g) to a CommandBuilder.
/// This ensures variables set via config or runtime `set-environment` are explicitly
/// passed to every child pane, in addition to process inheritance.
pub fn apply_user_environment(builder: &mut CommandBuilder, environment: &std::collections::HashMap<String, String>) {
    for (key, value) in environment {
        builder.env(key, value);
    }
}

/// Drop every name a new child must not inherit (`set-environment -r` and
/// hidden entries, #775) from the final environment block, whatever put it
/// there: the server process environment or the registry fill (#773).
pub fn apply_env_removals(builder: &mut CommandBuilder, names: &[String]) {
    for name in names {
        builder.env_remove(name);
    }
}

/// PowerShell env shim snippet — defines a `Global:env` function that translates
/// POSIX `env VAR=val ... command args` invocations into PowerShell equivalents.
///
/// Key design decisions for Windows + Claude Code agent teams compatibility:
///   1. POSIX backslash-escape removal uses `\\([^\w\\])` so that escapes like
///      `\@` and `\:` (produced by shell-quote) are stripped, while Windows
///      path separators (`\U` in `C:\Users`) are preserved (letter after `\`
///      is a `\w` character, so the regex does NOT match).
///   2. Escape stripping is applied to ALL arguments (env var values, the
///      command itself, and every trailing arg), not just env-var values.
///   3. `.js` / `.mjs` files are detected and automatically executed via
///      `node` because Windows associates `.js` with WScript.exe (WSH),
///      which cannot run Node.js code and instead shows error dialogs.
///   4. The shim is **always** installed (even when a native env.exe exists
///      on PATH) because Claude Code's shell-quote library produces POSIX
///      escapes (`\@`, `\:`) that native env.exe does not strip, causing
///      agent ID mismatches and spawn failures (psmux#172, #173, #180).
///      Users who need the raw env.exe can invoke it as `env.exe` explicitly.
///   5. `env` and the `claude` wrapper below are installed only when the name
///      is still free after the user's profile ran: a function, filter or
///      alias the user defined is theirs and must win in every pane (#805).
///      Test-Path on the Function: and Alias: drives costs microseconds,
///      unlike Get-Command, so pane startup does not slow down.
const ENV_SHIM_PS: &str = concat!(
    "if(-not((Test-Path Function:env) -or (Test-Path Alias:env))){ ",
    "function Global:env { ",
    // _pu: POSIX-unescape helper — strips `\` before non-word, non-backslash
    // chars (e.g. \@ → @, \: → :) produced by npm shell-quote.
    // SKIPS Windows absolute paths (C:\...) where `\` is a directory
    // separator, not a POSIX escape.  On Linux paths use `/` so
    // there's never a collision; on Windows `\@` in a path like
    // `node_modules\@anthropic-ai` must be preserved.
    "function _pu($s){if($s -match '^[A-Za-z]:\\\\'){return $s}; $s -replace '\\\\([^\\w\\\\])','$1'}; ",
    // _shebang: reads the first line of a script file and extracts the
    // interpreter, mimicking Linux kernel shebang execution.
    // Handles #!/usr/bin/env node, #!/usr/bin/node, #!/usr/bin/env deno, etc.
    "function _shebang($f){ ",
    "try{ $l=(Get-Content $f -TotalCount 1 -EA Stop); ",
    "if($l -match '^#!\\s*(.+)$'){ ",
    "$p=$Matches[1].Trim(); ",
    "if($p -match '/env\\s+(.+)$'){return ($Matches[1].Trim()-split'\\s+')[0]}; ",
    "return ($p-split'/')[-1] } }catch{}; $null }; ",
    "$v=@{}; $i=0; ",
    "while($i -lt $args.Count){ ",
    "if([string]$args[$i] -match '^([A-Za-z_]\\w*)=(.*)$'){ ",
    "$v[$Matches[1]]=(_pu $Matches[2]); $i++ ",
    "} else { break } }; ",
    "if($i -lt $args.Count){ ",
    "foreach($e in $v.GetEnumerator()){[Environment]::SetEnvironmentVariable($e.Key,$e.Value,'Process')}; ",
    "$cmd=(_pu ([string]$args[$i])); $rest=@(); ",
    "if($i+1 -lt $args.Count){$rest=@($args[($i+1)..($args.Count-1)]|ForEach-Object{_pu ([string]$_)})}; ",
    // For script files (.js/.mjs/.ts/.sh/.py/etc), read the shebang line
    // to determine the interpreter — exactly like Linux kernel does.
    // Falls back to node for .js/.mjs only if no shebang is found
    // (since Windows associates .js with WScript.exe, not node).
    "$interp=$null; ",
    "$resolved=$cmd; if($cmd -match '^''(.+)''$'){$resolved=$Matches[1]}; ",
    "if(Test-Path $resolved -EA 0){$interp=(_shebang $resolved)}; ",
    "if($interp){& $interp $cmd @rest} ",
    "elseif($cmd -match '\\.m?js$'){& node $cmd @rest} ",
    "else{& $cmd @rest} ",
    "} elseif($v.Count -gt 0){ ",
    "foreach($e in $v.GetEnumerator()){[Environment]::SetEnvironmentVariable($e.Key,$e.Value,'Process')} ",
    "} else { Get-ChildItem Env:|ForEach-Object{$_.Name+'='+$_.Value} } } }; ",
    // Claude Code teammate-mode wrapper (claude-code#26244, psmux#399):
    // Early standalone (Bun SFE) binaries ignored `teammateMode` from
    // settings.json, so psmux force-injected the `--teammate-mode` CLI flag.
    // Current Claude Code builds DO honour settings.json (debug log shows
    // `[TeammateModeSnapshot] Captured from config: ...`), and a CLI flag
    // outranks settings, so unconditional injection silently overrode an
    // explicit user choice.  The wrapper therefore injects ONLY when the user
    // has not configured teammateMode anywhere Claude Code reads it from:
    // an explicit CLI flag, managed settings, user-scope settings
    // (CLAUDE_CONFIG_DIR or ~/.claude), or a project's
    // .claude/settings(.local).json found by walking up from the CWD at call
    // time.  Disable entirely with: set -g claude-code-fix-tty off
    //
    // The real claude command is resolved at call time via Get-Command instead
    // of hardcoding claude.exe, because npm/nvm4w installs ship only claude.cmd
    // and claude.ps1 with no exe (psmux#475).  The CommandType filter
    // (Application = .exe/.cmd, ExternalScript = .ps1) excludes this wrapper
    // function itself, so there is no self-recursion.
    //
    // A `claude` function, filter or alias from the user's profile is left
    // alone (#805): the wrapper cannot chain to it (the filter above skips
    // functions on purpose), so replacing it would silently run a different
    // program than the one the user defined.
    "if($env:PSMUX_CLAUDE_TEAMMATE_MODE -and -not((Test-Path Function:claude) -or (Test-Path Alias:claude))){ ",
    // _psmux_tmcfg: $true when teammateMode is already configured in a settings
    // file Claude Code consults.  Checked at call time (not shim load time) so
    // cd'ing into a project with its own .claude/settings.json is honoured.
    "function Global:_psmux_tmcfg { ",
    "$fs=@(); ",
    "if($env:ProgramData){ $fs+=(Join-Path $env:ProgramData 'ClaudeCode/managed-settings.json') }; ",
    "$u=if($env:CLAUDE_CONFIG_DIR){$env:CLAUDE_CONFIG_DIR}else{Join-Path $env:USERPROFILE '.claude'}; ",
    "$fs+=(Join-Path $u 'settings.json'); ",
    "$d=$null; try{$d=(Get-Location -PSProvider FileSystem -EA Stop).ProviderPath}catch{}; ",
    "while($d){ ",
    "$fs+=(Join-Path $d '.claude/settings.json'); ",
    "$fs+=(Join-Path $d '.claude/settings.local.json'); ",
    "$p=Split-Path $d -Parent; if(-not $p -or $p -eq $d){break}; $d=$p }; ",
    "foreach($f in $fs){ try{ if((Test-Path -LiteralPath $f) -and ((Get-Content -LiteralPath $f -Raw) -match '\"teammateMode\"\\s*:')){ return $true } }catch{} }; ",
    "$false }; ",
    "function Global:claude { ",
    "$c=Get-Command claude -CommandType Application,ExternalScript -EA 0 | Select-Object -First 1; ",
    "if(-not $c){ $c='claude.exe' }; ",
    "if(($args -contains '--teammate-mode') -or (_psmux_tmcfg)){ & $c @args } ",
    "else{ & $c --teammate-mode $env:PSMUX_CLAUDE_TEAMMATE_MODE @args } } }",
);

/// PSReadLine prediction fix — disables predictions that crash with
/// NullReferenceException in GetHistoryItems() during ConPTY startup.
/// See https://github.com/psmux/psmux/issues/109
const PSRL_FIX: &str = concat!(
    "try { Set-PSReadLineOption -PredictionSource None -ErrorAction Stop } catch {}; ",
    "try { Set-PSReadLineOption -PredictionViewStyle InlineView -ErrorAction Stop } catch {}; ",
    "try { Remove-PSReadLineKeyHandler -Chord 'F2' -ErrorAction Stop } catch {}",
);

/// Minimal crash guard: saves the user's original PredictionSource, then
/// disables predictions to prevent the #109 NullReferenceException during
/// ConPTY startup.  Does NOT touch PredictionViewStyle or F2 so those stay
/// at whatever the system default is.  Used pre-profile when allow-predictions
/// is on (#150).
const PSRL_CRASH_GUARD: &str = concat!(
    "$Global:__psmux_origPred = try { (Get-PSReadLineOption).PredictionSource } catch { 'History' }; ",
    "try { Set-PSReadLineOption -PredictionSource None -ErrorAction Stop } catch {}",
);

/// Post-profile prediction restore: if PredictionSource is still None (meaning
/// the user's profile did not explicitly set it), restore the saved original.
/// If the profile DID set a value, we leave it alone.
/// Used post-profile when allow-predictions is on (#150).
const PSRL_PRED_RESTORE: &str = concat!(
    "if ((Get-PSReadLineOption).PredictionSource -eq 'None' -and $Global:__psmux_origPred -ne 'None') { ",
    "try { Set-PSReadLineOption -PredictionSource $Global:__psmux_origPred -ErrorAction Stop } catch {} ",
    "}",
);

/// Opt in history redirect: when `PSMUX_PSREADLINE_HISTORY` names a file,
/// the pane's PSReadLine reads and writes its history there instead of the
/// user's ConsoleHost_history.txt.  The test runner sets it so a suite's
/// keystrokes never land in the owner's history and a recalled line (Up,
/// a stray `ESC [ A`) can only ever be a line some test typed.  PSReadLine
/// loads history at the first prompt, after this init has run.  Unset (the
/// normal case) it is a single `if` that does nothing.
const PSRL_HISTORY_REDIRECT: &str = concat!(
    "if ($env:PSMUX_PSREADLINE_HISTORY) { try { Set-PSReadLineOption -HistorySavePath $env:PSMUX_PSREADLINE_HISTORY -ErrorAction Stop } catch {} }",
);

/// Source all four PowerShell profile scripts in the standard order.
/// Used with -NoProfile to give us control over execution order — we disable
/// PSReadLine predictions BEFORE the profile loads (preventing the
/// GetHistoryItems NullReferenceException), then re-disable after the profile
/// in case the user's profile re-enables predictions.
const PROFILE_SOURCE: &str = concat!(
    "foreach ($__p in @(",
    "$PROFILE.AllUsersAllHosts,",
    "$PROFILE.AllUsersCurrentHost,",
    "$PROFILE.CurrentUserAllHosts,",
    "$PROFILE.CurrentUserCurrentHost",
    ")) { if ($__p -and (Test-Path $__p)) { try { . $__p } catch { Write-Warning \"psmux: profile error in ${__p}: $_\" } } }",
);

/// Sync PowerShell's $PWD to the OS-level CWD (#111).
/// PowerShell's `cd` (Set-Location) only updates `$PWD` internally and
/// does NOT call Win32 SetCurrentDirectory(). This means the process PEB
/// still shows the original spawn directory, causing #{pane_current_path}
/// to always return the initial CWD.
///
/// Instead of wrapping the `prompt` function (which conflicts with prompt
/// customizers like Starship, oh-my-posh, etc.), we wrap the three cmdlets
/// that actually change directories: Set-Location, Push-Location, and
/// Pop-Location.  This is invisible to prompt customizers and survives
/// `. $PROFILE` reloads.
const CWD_SYNC: &str = concat!(
    "if (-not (Test-Path variable:Global:__psmux_cwd_hook)) { ",
    "$Global:__psmux_cwd_hook = $true; ",
    "try { [System.IO.Directory]::SetCurrentDirectory($PWD.ProviderPath) } catch {}; ",
    "function Global:Set-Location { ",
    "Microsoft.PowerShell.Management\\Set-Location @args; ",
    "try { [System.IO.Directory]::SetCurrentDirectory($PWD.ProviderPath) } catch {} ",
    "}; ",
    "function Global:Push-Location { ",
    "Microsoft.PowerShell.Management\\Push-Location @args; ",
    "try { [System.IO.Directory]::SetCurrentDirectory($PWD.ProviderPath) } catch {} ",
    "}; ",
    "function Global:Pop-Location { ",
    "Microsoft.PowerShell.Management\\Pop-Location @args; ",
    "try { [System.IO.Directory]::SetCurrentDirectory($PWD.ProviderPath) } catch {} ",
    "} }",
);

/// True when the resolved shell path is a PowerShell (either PowerShell 7
/// `pwsh.exe` or Windows PowerShell 5.1 `powershell.exe`) and therefore needs
/// the interactive `psrl_init` block. Besides the PSReadLine prediction fix,
/// that block installs the Set-Location hook that keeps the Win32 process CWD
/// in sync so `#{pane_current_path}` tracks `cd` (issue #495). Both spawn
/// paths (`build_command`'s interactive branch and `build_default_shell`) must
/// use this so 5.1 is never left without the hook.
pub(crate) fn shell_needs_psrl_init(path: &str) -> bool {
    let lower = path.to_lowercase();
    lower.contains("pwsh") || lower.contains("powershell")
}

/// Build the full interactive init string for PowerShell:
/// 1. Disable PSReadLine predictions (before profile — prevents #109 crash)
/// 2. Source the user's profile scripts
/// 3. If allow_predictions is false, re-disable predictions after the profile;
///    if allow_predictions is true, restore the saved original PredictionSource
///    only when the profile did not set one explicitly (#150)
/// 4. Install CWD sync hook (enables #{pane_current_path} — #111)
/// 5. Optionally append the env shim
fn build_psrl_init(env_shim: bool, allow_predictions: bool) -> String {
    let (pre_profile, post_profile) = if allow_predictions {
        (PSRL_CRASH_GUARD, PSRL_PRED_RESTORE)
    } else {
        (PSRL_FIX, PSRL_FIX)
    };
    let mut s = format!(
        "{}; {}; {}; {}; {}; {}",
        PSRL_HISTORY_REDIRECT, pre_profile, PROFILE_SOURCE, post_profile, PSRL_HISTORY_REDIRECT, CWD_SYNC
    );
    if env_shim {
        s.push_str("; ");
        s.push_str(ENV_SHIM_PS);
    }
    s
}

/// Init block for PowerShell panes where the user explicitly passed
/// `-NoProfile`: no profile sourcing, but the PSReadLine fix and the CWD-sync
/// hook still apply. The hook is what keeps `#{pane_current_path}` tracking
/// `cd` (#495) — it is unrelated to profiles and must not be dropped just
/// because profile sourcing is skipped.
fn build_psrl_init_noprofile(env_shim: bool) -> String {
    let mut s = format!("{}; {}; {}", PSRL_HISTORY_REDIRECT, PSRL_FIX, CWD_SYNC);
    if env_shim {
        s.push_str("; ");
        s.push_str(ENV_SHIM_PS);
    }
    s
}

/// True when `prog`'s file stem is exactly a PowerShell executable (`pwsh` or
/// `powershell`). Stricter than `shell_needs_psrl_init` (which substring
/// matches anywhere in the path) — used for directly spawned commands, where
/// appending PowerShell flags to a non-PowerShell exe would break it.
#[cfg(windows)]
fn is_powershell_program(prog: &str) -> bool {
    std::path::Path::new(prog)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| {
            let lower = s.to_ascii_lowercase();
            lower == "pwsh" || lower == "powershell"
        })
        .unwrap_or(false)
}

/// True when the args of a directly spawned PowerShell leave it interactive:
/// every arg is a `-Flag` and none of them executes a command or script
/// (`-Command`, `-File`, `-EncodedCommand` or their short forms). A
/// positional arg means a script/command (pwsh treats it as `-File`,
/// powershell as `-Command`), so the pane is not an interactive shell and
/// must not get the init block appended.
#[cfg(windows)]
fn powershell_args_interactive(args: &[String]) -> bool {
    args.iter().all(|a| {
        if !a.starts_with('-') {
            return false;
        }
        let flag = a.trim_start_matches('-').to_ascii_lowercase();
        !matches!(
            flag.as_str(),
            "command" | "c" | "file" | "f" | "encodedcommand" | "e" | "ec"
        )
    })
}

/// On Windows, translate Unix-style shell wrappers to Windows equivalents.
///
/// Tools like Overstory wrap agent commands in `/bin/bash -c '...'` for
/// environment setup (unset/export). This doesn't work on Windows because
/// `/bin/bash` doesn't exist. This function:
/// 1. If the command is `/bin/bash -c '...'` or `/bin/sh -c '...'`, try to
///    find `bash.exe` in PATH and rewrite to use the resolved path.
/// 2. If bash isn't available, extract the inner script and translate
///    common bash patterns (unset, export, &&) to PowerShell equivalents.
/// 3. For other Unix absolute paths (/usr/bin/foo), try to resolve the
///    basename from PATH.
#[cfg(windows)]
fn resolve_unix_path(cmd: &str) -> String {
    let trimmed = cmd.trim();

    // General case: resolve Unix absolute paths (e.g. /usr/bin/python3)
    if trimmed.starts_with('/') {
        let parts: Vec<&str> = trimmed.splitn(2, char::is_whitespace).collect();
        let program = parts[0];
        let basename = std::path::Path::new(program)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(program);
        if let Ok(resolved) = which::which(basename) {
            let rest = if parts.len() > 1 { parts[1] } else { "" };
            if rest.is_empty() {
                return format!("\"{}\"", resolved.to_string_lossy());
            } else {
                return format!("\"{}\" {}", resolved.to_string_lossy(), rest);
            }
        }
    }

    // No translation needed
    cmd.to_string()
}

/// Detect if a command is a `/bin/bash -c '...'` or similar pattern.
/// Returns Some((inner_script, shell_name)) if matched.
#[cfg(windows)]
fn detect_bash_c_wrapper(cmd: &str) -> Option<(&str, &str)> {
    let shell_prefixes = [
        ("/bin/bash -c ", "bash"),
        ("/bin/sh -c ", "sh"),
        ("/usr/bin/bash -c ", "bash"),
        ("/usr/bin/sh -c ", "sh"),
        ("/usr/bin/env bash -c ", "bash"),
        ("/usr/bin/env sh -c ", "sh"),
    ];
    for (prefix, shell_name) in &shell_prefixes {
        if cmd.starts_with(prefix) {
            let rest = &cmd[prefix.len()..];
            // Strip outer quotes (single or double)
            // len >= 2: a lone quote both starts and ends with itself, and
            // [1..0] panicked the server (#712 audit).
            let inner = if rest.len() >= 2
                && ((rest.starts_with('\'') && rest.ends_with('\''))
                    || (rest.starts_with('"') && rest.ends_with('"')))
            {
                &rest[1..rest.len() - 1]
            } else {
                rest
            };
            return Some((inner, shell_name));
        }
    }
    None
}

/// Parse a bash-style env setup script and extract environment modifications
/// plus the final command.  Returns (env_removes, env_sets, final_command).
///
/// This approach is **shell-agnostic**: instead of translating bash syntax to
/// PowerShell/cmd syntax, we parse the env operations and apply them directly
/// on the `CommandBuilder` (via `env_remove()` / `env()`).  The final command
/// is then executed through whatever default shell the user has configured,
/// without any env-manipulation syntax that could be shell-incompatible.
#[cfg(windows)]
fn parse_bash_env_script(script: &str) -> (Vec<String>, Vec<(String, String)>, String) {
    let mut removes: Vec<String> = Vec::new();
    let mut sets: Vec<(String, String)> = Vec::new();
    let mut final_parts: Vec<String> = Vec::new();

    let segments: Vec<&str> = script.split("&&").collect();
    for seg in &segments {
        let seg = seg.trim();
        if seg.is_empty() { continue; }

        if seg.starts_with("unset ") {
            let vars: Vec<&str> = seg["unset ".len()..].split_whitespace().collect();
            for var in vars {
                removes.push(var.to_string());
            }
        } else if seg.starts_with("export ") {
            let assign = &seg["export ".len()..];
            if let Some(eq_pos) = assign.find('=') {
                let var = assign[..eq_pos].to_string();
                let mut val = assign[eq_pos + 1..].trim().to_string();
                // Strip outer quotes
                if val.len() >= 2
                    && ((val.starts_with('"') && val.ends_with('"'))
                        || (val.starts_with('\'') && val.ends_with('\'')))
                {
                    val = val[1..val.len() - 1].to_string();
                }
                // Resolve $PATH / ${PATH} references to the actual current PATH value.
                // Also fix Unix `:` separator to Windows `;`.
                if let Ok(current_path) = std::env::var("PATH") {
                    val = val.replace(":$PATH", &format!(";{}", current_path))
                             .replace(":${PATH}", &format!(";{}", current_path))
                             .replace("$PATH:", &format!("{};", current_path))
                             .replace("${PATH}:", &format!("{};", current_path))
                             .replace("$PATH", &current_path)
                             .replace("${PATH}", &current_path);
                }
                sets.push((var, val));
            }
        } else {
            // Final command or unknown segment — preserve as-is
            final_parts.push(seg.to_string());
        }
    }

    let final_cmd = final_parts.join(" && ");
    (removes, sets, final_cmd)
}

/// Strip one layer of matching single or double quotes from a token.
#[cfg(windows)]
fn strip_quotes(s: &str) -> &str {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('\'') && s.ends_with('\'')) || (s.starts_with('"') && s.ends_with('"')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

/// Detect the POSIX `env VAR=val ... <program> <args>` launch idiom, optionally
/// preceded by `cd <dir> &&`.  Tools written for real tmux (notably Claude Code
/// agent-teams, which launches each teammate with
/// `cd '<cwd>' && env CLAUDECODE=1 ... '<claude>' --agent-id ...`) use it.
/// Under PowerShell `env` is not a command, so psmux would run the pane command
/// through pwsh and it dies with "env: The term 'env' is not recognized"
/// (intermittent: it only works when Git's usr\bin happens to be on PATH).
///
/// We parse the `cd` target and the `VAR=val` assignments out and return
/// `(cwd_override, env_sets, remaining_command)` so the caller can apply cwd/env
/// directly on the CommandBuilder and run the program without the `env` prefix,
/// independent of PATH.  Returns None when the `env ` idiom is not present.
/// (issue #399)
/// Byte offset of the first `&&` that is NOT inside a quoted segment, so a
/// directory whose name happens to contain `&&` cannot cut the `cd` operand
/// short.
#[cfg(windows)]
fn find_unquoted_ampamp(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
            }
            None => {
                if c == b'\'' || c == b'"' {
                    quote = Some(c);
                } else if c == b'&' && i + 1 < b.len() && b[i + 1] == b'&' {
                    return Some(i);
                }
            }
        }
        i += 1;
    }
    None
}

/// Quote one already-unquoted token so it survives a PowerShell `&` call as a
/// single literal argument.  Only tokens that would otherwise be split (or that
/// carry a quote of their own) are wrapped, so the common no-space case keeps
/// the exact text the caller sent.
#[cfg(windows)]
fn quote_for_pwsh(tok: &str) -> String {
    if tok.is_empty() {
        return "''".to_string();
    }
    if tok.chars().any(|c| c.is_whitespace()) || tok.contains('\'') || tok.contains('"') {
        format!("'{}'", tok.replace('\'', "''"))
    } else {
        tok.to_string()
    }
}

/// Detect the POSIX `env VAR=val ... <program> <args>` launch idiom, optionally
/// preceded by `cd <dir> &&`.  Tools written for real tmux (notably Claude Code
/// agent-teams, which launches each teammate with
/// `cd '<cwd>' && env CLAUDECODE=1 ... '<claude>' --agent-id ...`) use it.
///
/// The scan is quote aware end to end (#634).  It used to cut tokens on plain
/// whitespace, so a single assignment whose value carried a space — POSIX
/// quoted exactly as `env` expects, e.g.
/// `env XDIR='D:\POC Code\todosample' '<prog>'` — was chopped in half: `XDIR`
/// took only `'D:\POC`, and the orphaned tail `Code\todosample'` became the
/// program.  The pane then ran `& Code\todosample' ...` and PowerShell, which
/// reads `Name\Command` as a module qualified call, answered
/// "The module 'Code' could not be loaded", which is what every teammate pane
/// showed when the project lived under a path with a space in it.
#[cfg(windows)]
fn detect_env_prefix_command(cmd: &str) -> Option<(Option<String>, Vec<(String, String)>, String)> {
    let mut rest = cmd.trim();
    let mut cwd_override: Option<String> = None;

    // Optional leading `cd <dir> && `
    if let Some(after_cd) = rest.strip_prefix("cd ") {
        if let Some(amp) = find_unquoted_ampamp(after_cd) {
            cwd_override = Some(strip_quotes(after_cd[..amp].trim()).to_string());
            rest = after_cd[amp + 2..].trim();
        }
    }

    // Must be the `env ` idiom to apply this handling.
    let after_env = rest.strip_prefix("env ")?;

    // Consume leading `KEY=VALUE` tokens; the first non-assignment token begins
    // the program + args.  Tokenising honours quotes, so a quoted value keeps
    // its spaces instead of spilling into the program position.
    let tokens = split_spawn_tokens(after_env);
    let mut env_sets: Vec<(String, String)> = Vec::new();
    let mut idx = 0;
    while idx < tokens.len() {
        let tok = &tokens[idx];
        if let Some(eq) = tok.find('=') {
            let key = &tok[..eq];
            if !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                env_sets.push((key.to_string(), tok[eq + 1..].to_string()));
                idx += 1;
                continue;
            }
        }
        break;
    }

    if idx >= tokens.len() {
        return None;
    }
    // Re-quote for the `&` call the caller builds: the tokeniser consumed the
    // original quotes, so a program (or argument) holding a space has to get
    // them back or PowerShell would split it again.
    let remainder = tokens[idx..]
        .iter()
        .map(|t| quote_for_pwsh(t))
        .collect::<Vec<String>>()
        .join(" ");
    Some((cwd_override, env_sets, remainder))
}

/// Split a spawn-command string into whitespace-separated tokens, honouring
/// double- and single-quoted segments (quotes are consumed).  Used by the
/// direct-spawn path below to recover `program + args` from strings like
/// `"C:/Program Files/Git/bin/bash.exe" --login -i`.
#[cfg(windows)]
fn split_spawn_tokens(cmd: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in cmd.chars() {
        match quote {
            Some(q) => {
                if c == q { quote = None; } else { cur.push(c); }
            }
            None => match c {
                '"' | '\'' => quote = Some(c),
                c if c.is_whitespace() => {
                    if !cur.is_empty() { tokens.push(std::mem::take(&mut cur)); }
                }
                _ => cur.push(c),
            },
        }
    }
    if !cur.is_empty() { tokens.push(cur); }
    tokens
}

/// A POSIX launch line read into its parts (#399, #1077).
///
/// Tools written for tmux start a pane program with a short sh script:
/// `cd '<dir>' && exec env VAR=val ... '<prog>' args`, often wrapped in
/// `/bin/sh -c "..."` (Claude Code 2.1.329 teammate panes). Under tmux, sh
/// runs it: `cd` moves, `env` sets the variables, and `exec` replaces sh with
/// the program. psmux has no sh to lean on (the pane shell is usually pwsh,
/// which has neither `exec` nor `env`), so the line is taken apart here and
/// each part is applied on the CommandBuilder instead.
#[cfg(windows)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LaunchLine {
    /// `cd <dir>` target, quotes removed.
    pub cwd: Option<String>,
    /// `unset VAR` from a wrapped script.
    pub env_removes: Vec<String>,
    /// `export VAR=val` from a wrapped script, then `env VAR=val` pairs, in
    /// the order sh would apply them.
    pub env_sets: Vec<(String, String)>,
    /// Program and arguments, quotes removed.
    pub argv: Vec<String>,
    /// sh would REPLACE itself with the program: the line said `exec`, or it
    /// came wrapped in `/bin/sh -c` (sh is the program that would have run
    /// it, so no other shell belongs between the pane and the program).
    pub replaces_shell: bool,
}

/// The script of a `<sh> -c <script>` argv: the `--` form respawn-pane and
/// split-window carry (`respawn-pane -k -- /bin/sh -c "<cmd>"`).
#[cfg(windows)]
fn sh_c_script_from_argv(tokens: &[String]) -> Option<&str> {
    if tokens.len() != 3 || tokens[1] != "-c" {
        return None;
    }
    let lower = tokens[0].to_ascii_lowercase().replace('\\', "/");
    let is_sh = matches!(
        lower.as_str(),
        "/bin/sh" | "/bin/bash" | "/usr/bin/sh" | "/usr/bin/bash"
    );
    if is_sh { Some(tokens[2].as_str()) } else { None }
}

/// Read `[cd <dir> &&] [exec] [env [VAR=val]...] prog args` into a
/// LaunchLine. With `require_marker`, the line must carry `exec` or `env`
/// (an unwrapped `cd x && prog` stays with the pane shell, as before).
#[cfg(windows)]
fn parse_launch_tail(script: &str, require_marker: bool) -> Option<LaunchLine> {
    let mut rest = script.trim();
    let mut cwd: Option<String> = None;
    if let Some(after_cd) = rest.strip_prefix("cd ") {
        let amp = find_unquoted_ampamp(after_cd)?;
        cwd = Some(strip_quotes(after_cd[..amp].trim()).to_string());
        rest = after_cd[amp + 2..].trim();
    }
    let mut exec = false;
    if let Some(after) = rest.strip_prefix("exec ") {
        exec = true;
        rest = after.trim_start();
    }
    let mut tokens = split_spawn_tokens(rest);
    let mut env_sets: Vec<(String, String)> = Vec::new();
    let mut env = false;
    if tokens.first().map(|t| t == "env").unwrap_or(false) {
        env = true;
        tokens.remove(0);
        while let Some(tok) = tokens.first() {
            let Some(eq) = tok.find('=') else { break };
            let key = &tok[..eq];
            if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                break;
            }
            env_sets.push((key.to_string(), tok[eq + 1..].to_string()));
            tokens.remove(0);
        }
    }
    if require_marker && !exec && !env {
        return None;
    }
    if tokens.is_empty() {
        return None;
    }
    Some(LaunchLine { cwd, env_removes: Vec::new(), env_sets, argv: tokens, replaces_shell: exec })
}

/// Recognise a POSIX launch line in a pane command, in any of the forms the
/// spawn paths receive it:
///   * `/bin/sh -c "<script>"` as one string (split-window with the words
///     joined, `#{pane_start_command}` shows this),
///   * `-- /bin/sh -c <script>` (the argv form, respawn-pane),
///   * an unwrapped `[cd <dir> &&] [exec] env ...` line (#399).
///
/// Inside a wrapper, `unset`/`export` steps are honoured, and `cd <dir> &&
/// prog` alone also counts, since sh would have run it. A wrapped script with
/// no `cd`, `exec` or `env` (an Overstory style `unset X && prog`) is left to
/// the older wrapper handling, which keeps its established behaviour.
#[cfg(windows)]
pub(crate) fn parse_launch_line(command: &str) -> Option<LaunchLine> {
    let trimmed = command.trim();
    let script: Option<String> = if let Some(rest) = trimmed.strip_prefix("--") {
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let toks = decode_argv(rest);
        if let Some(s) = sh_c_script_from_argv(&toks) {
            Some(s.to_string())
        } else {
            // A single token after `--` keeps string semantics.
            if toks.len() == 1 {
                return parse_launch_line(&toks[0]);
            }
            // `-- env A=1 prog` style argv: the joined words are the line.
            let joined = rest.trim();
            return parse_launch_tail(joined, true);
        }
    } else {
        detect_bash_c_wrapper(trimmed).map(|(inner, _)| inner.to_string())
    };
    match script {
        Some(script) => {
            let (removes, sets, final_cmd) = parse_bash_env_script(&script);
            let marked = final_cmd.trim_start().starts_with("cd ")
                || final_cmd.trim_start().starts_with("exec ")
                || final_cmd.trim_start().starts_with("env ");
            if !marked {
                return None;
            }
            let mut line = parse_launch_tail(&final_cmd, false)?;
            line.env_removes = removes;
            let mut all_sets = sets;
            all_sets.append(&mut line.env_sets);
            line.env_sets = all_sets;
            line.replaces_shell = true;
            Some(line)
        }
        None => parse_launch_tail(trimmed, true),
    }
}

/// True when the argv words hold no shell syntax, so they can be handed to
/// the program as they are (what `exec` does in sh).
#[cfg(windows)]
fn launch_argv_is_plain(argv: &[String]) -> bool {
    !argv.iter().any(|w| {
        matches!(w.as_str(), "&&" | "||" | "|" | ";" | "&" | "<" | ">" | ">>" | "2>&1")
            || w.contains('$')
            || w.contains('`')
            || w.starts_with('>')
            || w.starts_with('<')
            || w.ends_with(';')
    })
}

/// True when CreateProcess (through `build_argv_command`) can start this
/// program by itself: an existing file path, or a bare name PATH resolves to
/// an `.exe`, `.com`, `.bat` or `.cmd`. Anything else (a `.ps1`, a PowerShell
/// alias or function) needs the pane shell.
#[cfg(windows)]
fn launch_program_spawnable(prog: &str) -> bool {
    let p = prog.replace('/', "\\");
    if p.contains('\\') {
        let lower = p.to_ascii_lowercase();
        let runnable_ext = [".exe", ".com", ".bat", ".cmd"].iter().any(|e| lower.ends_with(e));
        if std::path::Path::new(&p).is_file() {
            return runnable_ext;
        }
        // CreateProcess appends .exe to a path given without an extension.
        return std::path::Path::new(&format!("{}.exe", p)).is_file();
    }
    // A bare name: an image CreateProcess runs alone (bare_program_image also
    // keeps Store images off this route under SSH), or a batch script that
    // build_argv_command hands to cmd.exe.
    bare_program_image(&p).is_some() || batch_script_target(&p).is_some()
}

/// Write a LaunchLine's program and arguments as a command for the given
/// pane shell, for the cases that still go through one.
#[cfg(windows)]
fn render_launch_for_shell(shell_path: &str, argv: &[String]) -> String {
    let stem = std::path::Path::new(shell_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if stem == "cmd" {
        argv.iter()
            .map(|t| {
                if t.is_empty() || t.chars().any(|c| c.is_whitespace()) {
                    format!("\"{}\"", t)
                } else {
                    t.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    } else if matches!(stem.as_str(), "bash" | "sh" | "zsh" | "fish" | "dash" | "ash") {
        argv.iter()
            .map(|t| {
                if !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,\\".contains(c)) {
                    t.clone()
                } else {
                    format!("'{}'", t.replace('\'', "'\\''"))
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        // pwsh / powershell: the call operator runs a quoted program path.
        format!(
            "& {}",
            argv.iter().map(|t| quote_for_pwsh(t)).collect::<Vec<_>>().join(" ")
        )
    }
}

/// Build the pane process for a LaunchLine.
///
/// When sh would have replaced itself with the program (`exec`, or the line
/// came wrapped in `/bin/sh -c`) and the words are a plain program call, the
/// program is started directly, exactly as tmux ends up with it: no shell
/// stays between the pane and the program, whatever the pane shell is
/// (pwsh, powershell or cmd), and nothing depends on an `exec` or `env`
/// command existing. Otherwise the program runs through the pane shell,
/// written in that shell's syntax, with the `env` and `cd` parts applied on
/// the builder rather than left in the text for the shell to choke on.
#[cfg(windows)]
fn build_launch_command(line: &LaunchLine, shell: Option<&str>, env_shim: bool, allow_predictions: bool) -> CommandBuilder {
    let apply = |builder: &mut CommandBuilder| {
        if let Some(dir) = line.cwd.as_deref() {
            if std::path::Path::new(dir).is_dir() {
                builder.cwd(dir);
            }
        }
        for var in &line.env_removes { builder.env_remove(var); }
        for (k, v) in &line.env_sets { builder.env(k, v); }
    };
    if line.replaces_shell
        && launch_argv_is_plain(&line.argv)
        && launch_program_spawnable(&line.argv[0])
    {
        let mut builder = build_argv_command_in(&line.argv, shell, env_shim, allow_predictions);
        apply(&mut builder);
        return builder;
    }
    let shell = shell.map(|s| s.to_string()).unwrap_or_else(|| "pwsh.exe".to_string());
    let text = render_launch_for_shell(&shell, &line.argv);
    let mut builder = CommandBuilder::new(&shell);
    if let Ok(dir) = std::env::current_dir() { builder.cwd(dir); }
    apply_bare_env_if_set(&mut builder);
    builder.env("TERM", "xterm-256color");
    builder.env("COLORTERM", "truecolor");
    builder.env("PSMUX_SESSION", "1");
    apply(&mut builder);
    let stem = std::path::Path::new(&shell).file_stem()
        .and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
    if stem == "pwsh" || stem == "powershell" {
        builder.args(["-NoLogo", "-Command", &text]);
    } else if matches!(stem.as_str(), "bash" | "sh" | "zsh" | "fish" | "dash" | "ash") {
        builder.args(["-c", &text]);
    } else {
        // cmd.exe: a quoted program path inside a `/C` argument would reach
        // cmd with CreateProcess `\"` escapes it cannot read. Carry the line
        // in a variable cmd expands once, as build_argv_command does for
        // batch scripts (#794).
        builder.env(BATCH_LINE_ENV, &text);
        builder.args(["/d", "/c", &format!("%{}%", BATCH_LINE_ENV)]);
    }
    builder
}

/// Apply a launch line's `cd` and environment on top of everything the spawn
/// site layered on (the `-c` start directory, the session environment,
/// `-e`). Under tmux these run inside sh AFTER the pane's directory and
/// environment are set, so they win; a split-window from a client sitting in
/// another directory must still start the program in the `cd` target.
/// A `cd` to a directory that does not exist is skipped (the pane then starts
/// where the spawn site put it rather than failing to spawn at all).
pub fn apply_launch_overrides(builder: &mut CommandBuilder, command: Option<&str>) {
    #[cfg(windows)]
    {
        let Some(cmd) = command else { return };
        let Some(line) = parse_launch_line(cmd) else { return };
        if let Some(dir) = line.cwd.as_deref() {
            if std::path::Path::new(dir).is_dir() {
                builder.cwd(dir);
            }
        }
        for var in &line.env_removes { builder.env_remove(var); }
        for (k, v) in &line.env_sets { builder.env(k, v); }
    }
    #[cfg(not(windows))]
    let _ = (builder, command);
}

/// tmux parity for window/pane commands (issues #492, #493): tmux execs a
/// multi-argument shell-command DIRECTLY (spawn.c: `execvp(argv[0], argv)`)
/// and only routes single strings through `$SHELL -c`.  psmux wrapped every
/// command in `<shell> -Command "<cmd>"`, which (a) leaves a wrapper
/// powershell process around every pane (#493) and (b) breaks quoted
/// executable paths containing spaces, which pwsh cannot parse as a bare
/// statement (#492).
///
/// Resolve the command to `Some((program, args))` when it is an EXPLICIT
/// executable path we can spawn directly:
///   - shell syntax (pipes, redirects, `&&`, variables, ...) → None (needs a
///     real shell);
///   - the whole string is an existing executable path (spaces included);
///   - a quoted first token, or the longest token-prefix, is an existing
///     executable path (handles unquoted space paths with arguments).
///
/// A BARE program name also qualifies, but only with arguments after it and
/// only when PATH resolves it to an image CreateProcessW can run by itself
/// (see `bare_program_image`).  That is tmux's own rule: a multi-argument
/// shell-command is `execvp`'d, a single one goes to the shell.  It matters
/// far more on Windows than on Unix, because the shell psmux would otherwise
/// interpose is pwsh, not sh: `new-session pwsh -NoLogo -NoProfile -File x`
/// used to spawn `pwsh -NoLogo -Command "pwsh ..."`, and that outer pwsh cost
/// a measured 238ms of pure launch latency while also sourcing the user's
/// profile, which the inner `-NoProfile` had asked to skip.  The historical
/// carve-out that kept bare names on the shell route, namely console utilities
/// like timeout.exe supposedly needing the shell to re-establish console stdin,
/// does not reproduce: `timeout /t 3`, `ping -n 2 127.0.0.1` and `nvim <file>`
/// all run correctly when spawned straight into the pane's ConPTY.
#[cfg(windows)]
fn try_direct_spawn(cmd: &str) -> Option<(String, Vec<String>)> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() { return None; }
    // pwsh call-operator form produced by the env-prefix path (#399) keeps
    // its established shell route.
    if trimmed.starts_with('&') { return None; }
    let has_separator = trimmed.contains('/') || trimmed.contains('\\');
    let exists_as_program = |p: &str| -> Option<String> {
        if !(p.contains('/') || p.contains('\\')) { return None; }
        let path = std::path::Path::new(p);
        if path.is_file() { return Some(p.to_string()); }
        if !p.to_ascii_lowercase().ends_with(".exe") {
            let with_exe = format!("{}.exe", p);
            if std::path::Path::new(&with_exe).is_file() { return Some(with_exe); }
        }
        None
    };
    // CreateProcess is picky about forward slashes in the application path
    // (unix style `C:/...` is how users write these commands), so normalize
    // the program to backslashes before spawning.
    let normalize = |p: String| p.replace('/', "\\");
    // Whole string as one path — covers `C:/Program Files/Git/bin/bash.exe`
    // exactly as users write it in bind-key/new-window (quotes already
    // consumed by the command parser).  Checked BEFORE the metacharacter
    // bail so `C:\Program Files (x86)\...` paths are still resolved.
    if has_separator {
        if let Some(prog) = exists_as_program(trimmed) {
            return Some((normalize(prog), Vec::new()));
        }
    }
    // Any shell metacharacter means the string needs a real shell.
    if trimmed.chars().any(|c| matches!(c, '&' | '|' | '<' | '>' | ';' | '`' | '$' | '(' | ')' | '%' | '\n' | '\r')) {
        return None;
    }
    let tokens = split_spawn_tokens(trimmed);
    if tokens.is_empty() { return None; }
    // Longest token-prefix that is an existing file: handles unquoted space
    // paths followed by arguments (`C:/Program Files/.../bash.exe --login`).
    if has_separator {
        for k in (1..=tokens.len()).rev() {
            let candidate = tokens[..k].join(" ");
            if let Some(prog) = exists_as_program(&candidate) {
                return Some((normalize(prog), tokens[k..].to_vec()));
            }
        }
    }
    // Bare program name WITH arguments (`pwsh -NoLogo -File x.ps1`, `nvim f`,
    // `git status`). The "with arguments" half is tmux's rule, not a hedge:
    // tmux execvp's a multi-argument shell-command and shells a single one
    // (spawn.c), so a lone `ls`/`cat`/`top` keeps the shell that has always
    // resolved it as a PowerShell alias.
    if tokens.len() > 1 {
        if let Some(prog) = bare_program_image(&tokens[0]) {
            return Some((prog, tokens[1..].to_vec()));
        }
    }
    None
}

/// PATH-resolve a bare program name to an image `CreateProcessW` can run on
/// its own, or `None` when the name belongs to a shell.
///
/// Only `.exe`/`.com` qualify. `npm` resolves to an extensionless Node script
/// and `<x>.cmd`/`.bat`/`.ps1` need their interpreter; handing any of those to
/// CreateProcessW fails the whole pane spawn with "%1 is not a valid Win32
/// application" (measured: `new-session -- npm --version` dies with os error
/// 193). A name that resolves to nothing at all is a shell builtin, function
/// or alias (`ls`, `Get-ChildItem`, `Start-Process`) and equally needs the
/// shell. Either way the caller keeps the shell route these commands have
/// always used.
#[cfg(windows)]
fn bare_program_image(token: &str) -> Option<String> {
    if token.contains('/') || token.contains('\\') { return None; }
    let resolved = cached_which(token);
    // cached_which echoes its input back when PATH has nothing for it.
    if resolved == token { return None; }
    let lower = resolved.to_ascii_lowercase();
    if !(lower.ends_with(".exe") || lower.ends_with(".com")) { return None; }
    // A Store-packaged (MSIX) image cannot be activated from an SSH-spawned
    // process at all (see `cached_shell`, which degrades to classic
    // powershell.exe for exactly this reason). Leave those on the shell route
    // so that degrade still happens instead of failing the spawn outright.
    if lower.contains("\\windowsapps\\")
        && (std::env::var_os("SSH_CONNECTION").is_some()
            || std::env::var_os("SSH_CLIENT").is_some())
    {
        return None;
    }
    Some(resolved)
}

/// The `cat` placeholder blocker in PowerShell: drain stdin until EOF, then
/// sleep forever (#580).
pub(crate) const POWERSHELL_CAT_BLOCKER: &str =
    "$__psmux_in=[Console]::In; while($__psmux_in.Read() -ge 0){}; Start-Sleep -Seconds 2147483";
/// A POSIX shell runs the real `cat`, as tmux does (`$SHELL -c cat`), so the
/// placeholder echoes and blocks exactly like tmux's. The #580 substitution
/// exists only for PowerShell's `Get-Content` alias and for CreateProcessW
/// finding no `cat`; neither applies here. Only when the shell cannot find a
/// `cat` (a bare MSYS bash without usr\bin on PATH) does it fall back to a
/// builtin read loop.
pub(crate) const POSIX_CAT_BLOCKER: &str =
    "if command -v cat >/dev/null 2>&1; then exec cat; fi; while read -r _psmux_l; do :; done; exec sleep 2147483";
/// The same for fish, in its own syntax.
pub(crate) const FISH_CAT_BLOCKER: &str =
    "if command -q cat; exec cat; end; while read -l _psmux_l; end; exec sleep 2147483";

/// How the `cat` placeholder is started for a given default shell (#1115).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CatBlocker {
    /// The pane shell is PowerShell: run this script through it as before.
    PaneShell(&'static str),
    /// The pane shell is a POSIX style shell: run `<shell> -c <script>`,
    /// which execs the real `cat` (tmux parity).
    PosixShell(&'static str),
    /// cmd.exe or any other shell that cannot express a blocker: start
    /// PowerShell itself with the PowerShell blocker.
    PowerShellDirect,
}

/// Pick the `cat` blocker for the shell `build_command` would use. `None`
/// is the no shell fallback, which is pwsh.exe.
pub(crate) fn cat_blocker_for_shell(shell: Option<&str>) -> CatBlocker {
    let Some(path) = shell else { return CatBlocker::PaneShell(POWERSHELL_CAT_BLOCKER) };
    // The same classification the shell route below uses for `-c`.
    let stem = std::path::Path::new(path.trim().trim_matches('"'))
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match stem.as_str() {
        "pwsh" | "powershell" => CatBlocker::PaneShell(POWERSHELL_CAT_BLOCKER),
        "fish" => CatBlocker::PosixShell(FISH_CAT_BLOCKER),
        "bash" | "sh" | "zsh" | "dash" | "ash" | "ksh" | "mksh" => {
            CatBlocker::PosixShell(POSIX_CAT_BLOCKER)
        }
        _ => CatBlocker::PowerShellDirect,
    }
}

/// The environment every pane gets, for the blocker builders.
#[cfg(windows)]
fn apply_blocker_env(builder: &mut CommandBuilder, cwd: Option<&std::path::Path>) {
    if let Some(dir) = cwd { builder.cwd(dir); }
    apply_bare_env_if_set(builder);
    builder.env("TERM", "xterm-256color");
    builder.env("COLORTERM", "truecolor");
    builder.env("PSMUX_SESSION", "1");
}

/// A PowerShell to run the blocker when the pane shell is not one: pwsh, then
/// Windows PowerShell (never a Store pwsh where that cannot start).
#[cfg(windows)]
fn blocker_powershell() -> String {
    let store_unusable = store_shell_unusable();
    for name in ["pwsh", "powershell"] {
        if let Ok(p) = which::which(name) {
            let p = p.to_string_lossy().into_owned();
            if !(is_store_shell_path(&p) && store_unusable) {
                return p;
            }
        }
    }
    "powershell.exe".to_string()
}

pub fn build_command(command: Option<&str>, env_shim: bool, allow_predictions: bool) -> CommandBuilder {
    build_command_in(command, None, env_shim, allow_predictions)
}

/// The program a configured `default-shell` names, resolved the way an
/// interactive default-shell pane resolves it ([`build_default_shell`]), for
/// running a pane COMMAND through it. tmux runs every command string through
/// `default-shell -c` (spawn.c); psmux used the SHELL variable for commands
/// even when default-shell named another shell, so `set -g default-shell cmd`
/// gave cmd panes but pwsh commands.
///
/// `None` when default-shell is unset (empty) or names nothing that exists:
/// then the command keeps the shell it always had ([`cached_shell`]).
pub fn command_shell_for(default_shell: &str) -> Option<String> {
    let value = default_shell.trim();
    if value.is_empty() { return None; }
    let (program, _args) = resolve_shell_program(value);
    let program = remap_git_bash_launcher(program);
    let resolved = cached_which(&program);
    if !std::path::Path::new(&resolved).is_file() { return None; }
    // A Store packaged shell cannot start under SSH or in session 0 (#924);
    // cached_shell already degrades to classic PowerShell there, so keep that
    // rather than fail every command spawn.
    if is_store_shell_path(&resolved) && store_shell_unusable() { return None; }
    Some(resolved)
}

/// [`build_command`] with the shell that runs a command string named:
/// `Some` for a configured default-shell (see [`command_shell_for`]), `None`
/// for the pane shell psmux has always picked (SHELL, then the
/// pwsh > powershell > cmd walk).
pub fn build_command_in(command: Option<&str>, shell: Option<&str>, env_shim: bool, allow_predictions: bool) -> CommandBuilder {
    let shell: Option<&str> = shell.or_else(|| cached_shell());
    // Capture CWD early — portable_pty on Windows defaults to USERPROFILE
    // (home dir) when no cwd is set on CommandBuilder, so we must set it
    // explicitly to honour the caller's working directory.
    let cwd = std::env::current_dir().ok();
    // tmux blocker idiom (issue #580): Claude Code's teammate backend (and
    // tmux scripting generally) creates placeholder panes with `-- cat` — on
    // Unix a process that blocks reading its terminal forever. On Windows a
    // bare `cat` either fails CreateProcessW (nothing on PATH) or hits
    // PowerShell's Get-Content alias, which prompts `Path[0]:` and leaves the
    // pane wedged at a parameter prompt. Substitute a faithful blocker: read
    // and discard stdin until EOF, then sleep forever (a ConPTY pane's stdin
    // never reaches EOF while the pane lives, so this blocks exactly like
    // `cat > /dev/null`). `respawn-pane -k` replaces it just like tmux.
    //
    // The blocker has to be written in the language of the shell that runs
    // it (#1115): with SHELL set to Git Bash or cmd.exe the PowerShell blocker
    // was a syntax error and the placeholder died before `respawn-pane -k`
    // could reach it.
    #[cfg(windows)]
    let command: Option<&str> = match command {
        Some(c) if matches!(c.trim(), "cat" | "cat -") => {
            match cat_blocker_for_shell(shell) {
                // Unchanged default route: the pane's PowerShell runs it.
                CatBlocker::PaneShell(script) => Some(script),
                CatBlocker::PosixShell(script) => {
                    let mut builder = CommandBuilder::new(shell.unwrap_or("sh"));
                    apply_blocker_env(&mut builder, cwd.as_deref());
                    builder.args(["-c", script]);
                    return builder;
                }
                CatBlocker::PowerShellDirect => {
                    let mut builder = CommandBuilder::new(blocker_powershell());
                    apply_blocker_env(&mut builder, cwd.as_deref());
                    builder.args(["-NoLogo", "-NoProfile", "-Command", POWERSHELL_CAT_BLOCKER]);
                    return builder;
                }
            }
        }
        other => other,
    };
    // POSIX launch lines (#399, #1077): `[/bin/sh -c] [cd d &&] [exec] [env
    // K=V...] prog args`, in the string or the `--` argv form.
    #[cfg(windows)]
    if let Some(line) = command.and_then(parse_launch_line) {
        return build_launch_command(&line, shell, env_shim, allow_predictions);
    }
    // tmux parity (#582): an explicit `-- prog args...` argv with more than
    // one token is exec'd DIRECTLY (tmux spawn.c execvp), never routed
    // through a shell wrapper. The CLI and server encode the argv form by
    // keeping the `--` marker at the head of the command string with each
    // token requoted; a single token after `--` keeps tmux's string
    // semantics (shell route), which also preserves the #580 teammate
    // respawn idiom `-- "<one quoted command>"`.
    #[cfg(windows)]
    let (command_owned, raw_argv): (Option<String>, Option<Vec<String>>) = match command {
        Some(c) => {
            let t = c.trim_start();
            match t.strip_prefix("--") {
                Some(rest) if rest.is_empty() => (None, None),
                Some(rest) if rest.starts_with(char::is_whitespace) => {
                    let toks = decode_argv(rest);
                    match toks.len() {
                        0 => (None, None),
                        1 => (Some(toks.into_iter().next().unwrap()), None),
                        _ => {
                            // Unix launch idioms (`env VAR=v prog`, `/bin/bash
                            // -c '...'`) need the string path's Windows
                            // translation (#399); direct-exec'ing `env` would
                            // fail outright.
                            //
                            // Nothing else leaves the argv: tmux execvp's it
                            // whatever its words hold (spawn.c). A `&`, `(`,
                            // `$` or backtick in a program path or an argument
                            // used to send the whole command to `<shell>
                            // -Command` as one flattened string, where the
                            // pane died or ran under pwsh (#794). That guard
                            // stood in for a wire format that lost quotes;
                            // every route now carries the words intact.
                            let tail = rest.trim();
                            if detect_bash_c_wrapper(tail).is_some()
                                || detect_env_prefix_command(tail).is_some()
                            {
                                (Some(tail.to_string()), None)
                            } else {
                                (None, Some(toks))
                            }
                        }
                    }
                }
                // e.g. "--foo": not the argv marker, an ordinary string.
                _ => (Some(c.to_string()), None),
            }
        }
        None => (None, None),
    };
    #[cfg(windows)]
    let command: Option<&str> = command_owned.as_deref();
    // A single token decoded from the `--` form can itself be the cat
    // blocker idiom; the substitution above ran before decoding, so route
    // it back through (depth is bounded: the plain "cat" string never
    // reaches this decoder again).
    #[cfg(windows)]
    if let Some(c) = command {
        if matches!(c.trim(), "cat" | "cat -") {
            return build_command_in(Some(c.trim()), shell, env_shim, allow_predictions);
        }
    }
    #[cfg(windows)]
    if let Some(tokens) = raw_argv {
        return build_argv_command_in(&tokens, shell, env_shim, allow_predictions);
    }
    if let Some(cmd) = command {
        // On Windows, detect `/bin/bash -c '...'` wrappers used by tools like
        // Overstory and omc for env var setup before launching agents.
        // Instead of translating to shell-specific syntax (which breaks if the
        // user's default shell is bash, cmd, or a different PowerShell version),
        // we parse the env operations from the bash script and apply them directly
        // on the CommandBuilder.  The final command is then passed to whatever
        // shell `cached_shell()` resolves to, env-manipulation-free.
        #[cfg(windows)]
        let (env_removes, env_sets, cmd, cwd_override, direct_ok) = {
            let trimmed = cmd.trim();
            if let Some((inner_script, _)) = detect_bash_c_wrapper(trimmed) {
                let (removes, sets, final_cmd) = parse_bash_env_script(inner_script);
                let final_cmd = if final_cmd.is_empty() {
                    cmd.to_string()
                } else {
                    resolve_unix_path(&final_cmd)
                };
                (removes, sets, final_cmd, None, false)
            } else if let Some((cwd_dir, sets, final_cmd)) = detect_env_prefix_command(trimmed) {
                // POSIX `env VAR=val <program>` idiom (issue #399: Claude Code
                // agent-teams teammate launch). Apply env/cwd directly and run the
                // program without the `env` prefix so it does not depend on the
                // `env` binary being on PATH. The program is a path/exe token, so
                // prefix the pwsh call operator `&` to invoke it rather than have
                // pwsh treat the first token as a string to print.
                (Vec::new(), sets, format!("& {}", final_cmd), cwd_dir, false)
            } else {
                (Vec::new(), Vec::new(), resolve_unix_path(cmd), None, true)
            }
        };
        #[cfg(not(windows))]
        let (env_removes, env_sets, cmd, cwd_override) = (Vec::<String>::new(), Vec::<(String, String)>::new(), cmd.to_string(), None::<String>);

        // An explicit `cd <dir>` from the launch idiom overrides the inherited CWD.
        let cwd = cwd_override
            .map(std::path::PathBuf::from)
            .or(cwd);

        // tmux parity (#492, #493): spawn plain program invocations DIRECTLY
        // instead of wrapping them in `<shell> -Command`. tmux only routes
        // shell-syntax command strings through a shell (spawn.c execvp's
        // multi-argument commands verbatim). This removes the lingering
        // powershell wrapper process around every command pane (#493) and
        // makes quoted executable paths containing spaces spawnable (#492).
        #[cfg(windows)]
        if direct_ok {
            if let Some((prog, prog_args)) = try_direct_spawn(&cmd) {
                let mut builder = CommandBuilder::new(&prog);
                if let Some(ref dir) = cwd { builder.cwd(dir); }
                apply_bare_env_if_set(&mut builder);
                builder.env("TERM", "xterm-256color");
                builder.env("COLORTERM", "truecolor");
                builder.env("PSMUX_SESSION", "1");
                for var in &env_removes { builder.env_remove(var); }
                for (k, v) in &env_sets { builder.env(k, v); }
                builder.args(&prog_args);
                // #495 follow-up: a directly spawned pwsh/powershell path is an
                // interactive PowerShell pane, and without psrl_init it lacks
                // the Set-Location hook, freezing #{pane_current_path} at the
                // spawn directory. Append the same init that default-shell
                // panes get, unless the user's args already execute a
                // command/script (then the pane is not an interactive shell).
                if is_powershell_program(&prog) && powershell_args_interactive(&prog_args) {
                    let has_noprofile = prog_args.iter()
                        .any(|a| a.eq_ignore_ascii_case("-NoProfile"));
                    let psrl_init = if has_noprofile {
                        build_psrl_init_noprofile(env_shim)
                    } else {
                        build_psrl_init(env_shim, allow_predictions)
                    };
                    if !has_noprofile {
                        builder.args(["-NoProfile"]);
                    }
                    builder.args(["-NoLogo", "-NoExit", "-Command", &psrl_init]);
                }
                return builder;
            }
        }

        let shell = shell.map(|s| s.to_string());

        match shell {
            Some(path) => {
                let mut builder = CommandBuilder::new(&path);
                if let Some(ref dir) = cwd { builder.cwd(dir); }
                // Apply PSMUX_BARE_ENV BEFORE adding our own envs, so the
                // overrides we add below survive env_clear (#167).
                apply_bare_env_if_set(&mut builder);
                builder.env("TERM", "xterm-256color");
                builder.env("COLORTERM", "truecolor");
                builder.env("PSMUX_SESSION", "1");
                for var in &env_removes { builder.env_remove(var); }
                for (k, v) in &env_sets { builder.env(k, v); }

                let stem = std::path::Path::new(&path).file_stem()
                    .and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
                if stem == "pwsh" || stem == "powershell" {
                    builder.args(["-NoLogo", "-Command", &cmd]);
                } else if matches!(stem.as_str(), "bash" | "sh" | "zsh" | "fish" | "dash" | "ash") {
                    builder.args(["-c", &cmd]);
                } else if stem == "cmd" {
                    cmd_line_args(&mut builder, &cmd);
                } else {
                    builder.args(["/C", &cmd]);
                }
                builder
            }
            None => {
                let mut builder = CommandBuilder::new("pwsh.exe");
                if let Some(ref dir) = cwd { builder.cwd(dir); }
                apply_bare_env_if_set(&mut builder);
                builder.env("TERM", "xterm-256color");
                builder.env("COLORTERM", "truecolor");
                builder.env("PSMUX_SESSION", "1");
                for var in &env_removes { builder.env_remove(var); }
                for (k, v) in &env_sets { builder.env(k, v); }
                builder.args(["-NoLogo", "-Command", &cmd]);
                builder
            }
        }
    } else {
        let shell = shell.map(|s| s.to_string());
        // PSReadLine v2.2.6+ enables PredictionSource HistoryAndPlugin by default.
        // Predictions cause display corruption in terminal multiplexers because
        // PSReadLine's VT rendering races with ConPTY output capture.
        // Issue #109: GetHistoryItems() throws NullReferenceException when
        // predictions are enabled in the profile before PSReadLine is fully
        // initialized inside ConPTY.  We use -NoProfile and source profiles
        // ourselves, sandwiching them between prediction-disable commands.
        let psrl_init = build_psrl_init(env_shim, allow_predictions);
        match shell {
            Some(path) => {
                let mut builder = CommandBuilder::new(&path);
                if let Some(ref dir) = cwd { builder.cwd(dir); }
                apply_bare_env_if_set(&mut builder);
                builder.env("TERM", "xterm-256color");
                builder.env("COLORTERM", "truecolor");
                builder.env("PSMUX_SESSION", "1");
                // Both PowerShell 7 (pwsh.exe) and Windows PowerShell 5.1
                // (powershell.exe) need psrl_init — it installs the
                // Set-Location hook that keeps #{pane_current_path} tracking
                // `cd` (issue #495). See shell_needs_psrl_init.
                if shell_needs_psrl_init(&path) {
                    builder.args(["-NoLogo", "-NoProfile", "-NoExit", "-Command", &psrl_init]);
                }
                builder
            }
            None => {
                let mut builder = CommandBuilder::new("pwsh.exe");
                if let Some(ref dir) = cwd { builder.cwd(dir); }
                apply_bare_env_if_set(&mut builder);
                builder.env("TERM", "xterm-256color");
                builder.env("COLORTERM", "truecolor");
                builder.env("PSMUX_SESSION", "1");
                // Apply the same -NoProfile + manual profile sourcing for
                // the fallback pwsh.exe path (previously had no PSRL fix).
                builder.args(["-NoLogo", "-NoProfile", "-NoExit", "-Command", &psrl_init]);
                builder
            }
        }
    }
}

/// Cached resolved default-shell path to avoid repeated `which::which()` scans.
static CACHED_DEFAULT_SHELL: std::sync::OnceLock<std::collections::HashMap<String, String>> = std::sync::OnceLock::new();
static CACHED_DEFAULT_SHELL_MAP: std::sync::Mutex<Option<std::collections::HashMap<String, String>>> = std::sync::Mutex::new(None);

/// Resolve a program name via `which`, caching the result.
fn cached_which(program: &str) -> String {
    // Fast path: check if already cached in the global OnceLock for the default
    // (most common case is always the same shell)
    let mut map = CACHED_DEFAULT_SHELL_MAP.lock().unwrap_or_else(|e| e.into_inner());
    let map = map.get_or_insert_with(std::collections::HashMap::new);
    if let Some(cached) = map.get(program) {
        return cached.clone();
    }
    let resolved = which::which(program).ok()
        .map(|p| prefer_app_execution_alias(p.to_string_lossy().into_owned()))
        .unwrap_or_else(|| program.to_string());
    map.insert(program.to_string(), resolved.clone());
    resolved
}

/// Split a shell config value into (program, extra_args), handling paths
/// that contain spaces (e.g. `C:/Program Files/Git/bin/bash.exe`).
///
/// Resolution order:
/// 1. If the whole string resolves to an existing executable, use it as-is.
/// 2. Otherwise, use quote-aware tokenising so that users can write
///    `"C:/Program Files/Git/bin/bash.exe" --login` with quotes.
fn resolve_shell_program(shell_path: &str) -> (String, Vec<String>) {
    // Fast path: whole string is the program (possibly with spaces in path).
    if std::path::Path::new(shell_path).is_file()
        || which::which(shell_path).is_ok()
    {
        return (shell_path.to_string(), vec![]);
    }

    // Quote-aware split (handles `"path with spaces" arg1 arg2`).
    let parsed = crate::commands::parse_command_line(shell_path);
    if parsed.is_empty() {
        return (shell_path.to_string(), vec![]);
    }
    if let Some(split) = unquoted_program_with_args(shell_path, &parsed[0]) {
        return split;
    }
    let program = parsed[0].clone();
    let extra = parsed[1..].to_vec();
    (program, extra)
}

/// An unquoted program path with a space in it and arguments after it, such
/// as `C:\Program Files\PowerShell\7\pwsh.exe -NoLogo`: the word split cut the
/// path at its first space, and `C:\Program` was spawned. tmux takes
/// default-shell as one path; psmux also takes arguments after the program,
/// so the program is the longest run of words from the start that names an
/// existing file and the rest are its arguments. The longest, not the first,
/// so a file planted at `C:\Program.exe` is never the one picked (the unquoted
/// path search CreateProcess does).
///
/// Only for an unquoted value whose first word is a path; a bare name
/// (`pwsh -NoLogo`) or a quoted program keeps the plain split and costs no
/// file checks. When no prefix names a file the plain split stands.
fn unquoted_program_with_args(shell_path: &str, first_word: &str) -> Option<(String, Vec<String>)> {
    let value = shell_path.trim_start();
    if value.starts_with('"') || value.starts_with('\'') {
        return None;
    }
    // The first word counts as a candidate too: if `C:\Program` exists, the
    // longer `C:\Program Files\...` still wins.
    if !(first_word.contains('\\') || first_word.contains('/')) {
        return None;
    }
    let mut program_end = None;
    let mut prev_space = false;
    for (i, c) in value.char_indices() {
        let space = c == ' ' || c == '\t';
        // The end of a word: Windows ignores trailing spaces in a path, so a
        // prefix that ends in one would name the same file with the space kept.
        if space && !prev_space && std::path::Path::new(&value[..i]).is_file() {
            program_end = Some(i);
        }
        prev_space = space;
    }
    let end = program_end?;
    Some((value[..end].to_string(), crate::commands::parse_command_line(&value[end..])))
}

/// Shell executable stems that are POSIX-style shells. When one of these is
/// the configured `default-shell` it is spawned as a login shell (`-l`),
/// matching tmux, so Git-Bash/MSYS2 profile scripts run and set up PATH
/// (`/usr/bin` and friends). Without this an MSYS2 bash/zsh pane starts with
/// only the inherited Windows PATH and the whole Unix toolchain is
/// unreachable (issue #474).
const POSIX_SHELL_STEMS: &[&str] = &["bash", "zsh", "sh", "fish", "dash", "ksh", "tcsh", "csh"];

/// True when `path`'s file stem names a POSIX-style shell.
pub(crate) fn is_posix_shell_path(path: &str) -> bool {
    std::path::Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| POSIX_SHELL_STEMS.contains(&s.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// `git-bash.exe` is a GUI launcher that spawns its own mintty window — as a
/// pane shell it produces a dead blank pane plus stray terminal windows
/// (issue #474). Substitute the real console `bash.exe` that ships beside it.
pub(crate) fn remap_git_bash_launcher(program: String) -> String {
    let path = std::path::Path::new(&program);
    let is_launcher = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("git-bash"))
        .unwrap_or(false);
    if is_launcher {
        if let Some(dir) = path.parent() {
            for candidate in [dir.join("bin").join("bash.exe"), dir.join("usr").join("bin").join("bash.exe")] {
                if candidate.is_file() {
                    return candidate.to_string_lossy().into_owned();
                }
            }
        }
    }
    program
}

/// Build a CommandBuilder that launches the given shell path interactively.
/// Used when `default-shell` / `default-command` is configured.
/// Supports pwsh, powershell, cmd, bash/zsh (spawned as login shells), and
/// any arbitrary executable.
pub fn build_default_shell(shell_path: &str, env_shim: bool, allow_predictions: bool) -> CommandBuilder {
    let (program, extra_args) = resolve_shell_program(shell_path);
    let program = remap_git_bash_launcher(program);

    // Resolve bare names via cached `which` — avoids repeated PATH scans.
    let resolved = cached_which(&program);

    let mut builder = CommandBuilder::new(&resolved);
    // Set CWD explicitly — portable_pty on Windows defaults to USERPROFILE
    // (home dir) when no cwd is set on CommandBuilder.
    if let Ok(dir) = std::env::current_dir() { builder.cwd(dir); }
    // PSMUX_BARE_ENV escape hatch (issue #167): clear inherited env before
    // adding our own.
    apply_bare_env_if_set(&mut builder);
    builder.env("TERM", "xterm-256color");
    builder.env("COLORTERM", "truecolor");
    builder.env("PSMUX_SESSION", "1");

    // Prepend extra arguments (e.g. -NoProfile) BEFORE our -NoExit/-Command block
    // so they're interpreted as flags rather than as -Command arguments.
    if !extra_args.is_empty() {
        builder.args(extra_args.clone());
    }

    if is_posix_shell_path(&resolved) {
        // Keep the pane's working directory: Git-Bash and MSYS2 login shells
        // otherwise `cd $HOME` from /etc/profile.
        builder.env("CHERE_INVOKING", "1");
        // tmux parity: the default shell runs as a login shell so profile
        // scripts set up PATH (/usr/bin under MSYS2) and oh-my-zsh style
        // configs load. Skipped when the user passed their own args — they
        // control the invocation then.
        if extra_args.is_empty() {
            builder.args(["-l"]);
        }
    } else if shell_needs_psrl_init(&resolved) {
        // Issue #109: -NoProfile + manual profile sourcing to prevent
        // PSReadLine GetHistoryItems NullReferenceException.
        // If the user already passed -NoProfile in extra_args, we still
        // add ours (PowerShell accepts duplicates harmlessly) and skip
        // profile sourcing only if they explicitly opted out.
        let has_noprofile = extra_args.iter()
            .any(|a| a.eq_ignore_ascii_case("-NoProfile"));
        let psrl_init = if has_noprofile {
            // User explicitly wants no profile — apply PSRL fix + CWD-sync
            // hook + shim. The CWD hook is unrelated to profiles and must
            // stay, or #{pane_current_path} freezes (#495).
            build_psrl_init_noprofile(env_shim)
        } else {
            build_psrl_init(env_shim, allow_predictions)
        };
        if !has_noprofile {
            builder.args(["-NoProfile"]);
        }
        builder.args(["-NoLogo", "-NoExit", "-Command", &psrl_init]);
    }

    builder
}

/// Build a CommandBuilder for direct execution (no shell wrapping).
/// raw_args[0] is the program, rest are its arguments.
/// Used when -- separator is specified in new-session.
pub fn build_raw_command(raw_args: &[String]) -> CommandBuilder {
    if raw_args.is_empty() {
        return build_command(None, true, false);
    }
    build_argv_command(raw_args, true, false)
}

/// Hand a command string to cmd.exe the way cmd reads it: `/S /C "<line>"`
/// written into the command line verbatim. cmd parses its own command line;
/// as an ordinary argument the line got CommandLineToArgvW `\"` escapes that
/// cmd reads literally, so any quote in it broke the command (`type "C:\a b"`
/// failed with "The filename, directory name, or volume label syntax is
/// incorrect"). `/S` makes cmd drop exactly the outer pair of quotes, so
/// what runs is the line as written, `%VAR%` expansion included. A line
/// without quotes reaches cmd the same as the old `/C "<line>"`.
#[cfg(windows)]
pub(crate) fn cmd_line_args(builder: &mut CommandBuilder, line: &str) {
    // A line break ends a cmd command line.
    let line = line.replace(['\r', '\n'], " ");
    builder.args(["/S", "/C"]);
    builder.raw_arg_tail(format!("\"{line}\""));
}

/// The variable a batch script's command line rides in to cmd.exe (#794).
#[cfg(windows)]
pub const BATCH_LINE_ENV: &str = "PSMUX_BATCH_LINE";

/// Spawn an explicit argument vector, the `-- prog args` form, as tmux does:
/// straight to the program (spawn.c execvp), never through a shell, whatever
/// the words hold (#582, #794). Every route that carries an argv ends here:
/// new-session's raw argv, and the `--` form new-window, split-window,
/// respawn-pane, respawn-window, new-pane and display-popup hand to
/// `build_command`.
///
/// Each word reaches the program as one argument: portable-pty quotes it for
/// CreateProcess by the CommandLineToArgvW rules (ArgvQuote: backslashes
/// doubled before a quote and at the end of a quoted word, `"` escaped).
///
/// A `.bat` or `.cmd` script cannot be started that way safely: CreateProcess
/// hands it to cmd.exe, which reads its command line with cmd's own syntax, so
/// an `&` or `|` in an argument would run as a command (the BatBadBut class).
/// Such a script gets a command line written for cmd (see
/// [`batch_command_line`]) and cmd.exe is started to run it.
pub fn build_argv_command(tokens: &[String], env_shim: bool, allow_predictions: bool) -> CommandBuilder {
    build_argv_command_in(tokens, None, env_shim, allow_predictions)
}

/// [`build_argv_command`] with the shell a `cat` placeholder is written for
/// (see [`build_command_in`]); a plain argv never runs through a shell.
pub fn build_argv_command_in(tokens: &[String], shell: Option<&str>, env_shim: bool, allow_predictions: bool) -> CommandBuilder {
    #[cfg(not(windows))]
    let _ = shell;
    // tmux blocker idiom (issue #580): `-- cat` / `-- cat -` is how Claude
    // Code's teammate backend creates its placeholder panes. A literal `cat`
    // fails CreateProcessW, so it gets the stdin-draining blocker that the
    // string route substitutes.
    #[cfg(windows)]
    {
        let blocker = match tokens {
            [only] => only == "cat",
            [first, second] => first == "cat" && second == "-",
            _ => false,
        };
        if blocker {
            return build_command_in(Some("cat"), shell, env_shim, allow_predictions);
        }
    }
    let cwd = std::env::current_dir().ok();
    // CreateProcess resolves bare names (cmd.exe, ping) via its own search
    // path; normalize unix-style forward slashes in the program like the
    // direct-spawn path does.
    #[cfg(windows)]
    let prog = tokens[0].replace('/', "\\");
    #[cfg(not(windows))]
    let prog = tokens[0].clone();
    let prog_args: Vec<String> = tokens[1..].to_vec();
    #[cfg(windows)]
    if let Some(script) = batch_script_target(&prog) {
        let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_string());
        let mut builder = CommandBuilder::new(&comspec);
        if let Some(ref dir) = cwd { builder.cwd(dir); }
        apply_bare_env_if_set(&mut builder);
        builder.env("TERM", "xterm-256color");
        builder.env("COLORTERM", "truecolor");
        builder.env("PSMUX_SESSION", "1");
        // cmd.exe expands `%PSMUX_BATCH_LINE%` once and then parses the
        // result, which is the line batch_command_line wrote for it; the
        // expanded text is not expanded again, so a `%` in an argument stays
        // literal. Written as an argument that needs no quoting, it reaches
        // cmd's /c untouched by CreateProcess quoting.
        builder.env(BATCH_LINE_ENV, batch_command_line(&script, &prog_args));
        builder.args(["/d", "/e:ON", "/v:OFF", "/c", &format!("%{}%", BATCH_LINE_ENV)]);
        return builder;
    }
    let mut builder = CommandBuilder::new(&prog);
    if let Some(ref dir) = cwd { builder.cwd(dir); }
    apply_bare_env_if_set(&mut builder);
    builder.env("TERM", "xterm-256color");
    builder.env("COLORTERM", "truecolor");
    builder.env("PSMUX_SESSION", "1");
    builder.args(&prog_args);
    // #495 follow-up, same as the direct-spawn path: an interactive
    // PowerShell needs psrl_init or #{pane_current_path} freezes.
    #[cfg(windows)]
    if is_powershell_program(&prog) && powershell_args_interactive(&prog_args) {
        let has_noprofile = prog_args.iter()
            .any(|a| a.eq_ignore_ascii_case("-NoProfile"));
        let psrl_init = if has_noprofile {
            build_psrl_init_noprofile(env_shim)
        } else {
            build_psrl_init(env_shim, allow_predictions)
        };
        if !has_noprofile {
            builder.args(["-NoProfile"]);
        }
        builder.args(["-NoLogo", "-NoExit", "-Command", &psrl_init]);
    }
    #[cfg(not(windows))]
    let _ = (env_shim, allow_predictions);
    builder
}

/// The script an argv's program names when it is a `.bat` or `.cmd` file,
/// given by path or found on PATH (a bare `npm` is `npm.cmd`).
#[cfg(windows)]
fn batch_script_target(prog: &str) -> Option<String> {
    let is_batch = |p: &str| {
        let lower = p.to_ascii_lowercase();
        lower.ends_with(".bat") || lower.ends_with(".cmd")
    };
    if is_batch(prog) {
        return Some(prog.to_string());
    }
    if !prog.contains('\\') && !prog.contains('/') {
        let resolved = cached_which(prog);
        if resolved != prog && is_batch(&resolved) {
            return Some(resolved);
        }
    }
    None
}

/// The command line cmd.exe runs for a batch script and its arguments, each
/// argument reaching the script as `%1`, `%2`... with cmd's syntax kept out
/// of it. The rules are Rust's own for `Command` on a batch file
/// (library/std/src/sys/args/windows.rs `make_bat_command_line`): the script
/// in quotes; an argument in quotes when it is empty, ends with `\`, or holds
/// a space or any ASCII symbol outside `#$*+-./:?@\_`; inside quotes a `"`
/// doubled, with the backslashes before it and before the closing quote
/// doubled. A line break would end the line, so it becomes a space.
#[cfg(windows)]
pub fn batch_command_line(script: &str, args: &[String]) -> String {
    const UNQUOTED: &str = r"#$*+-./:?@\_";
    let mut line = String::new();
    line.push('"');
    line.push_str(&script.replace('"', ""));
    line.push('"');
    for arg in args {
        let arg: String = arg.chars().map(|c| if c == '\r' || c == '\n' { ' ' } else { c }).collect();
        line.push(' ');
        let quote = arg.is_empty()
            || arg.ends_with('\\')
            || arg.chars().any(|c| {
                (c.is_ascii() && !(c.is_ascii_alphanumeric() || UNQUOTED.contains(c))) || c.is_control()
            });
        if quote {
            line.push('"');
        }
        let mut backslashes = 0usize;
        for c in arg.chars() {
            if c == '\\' {
                backslashes += 1;
            } else {
                if c == '"' {
                    line.extend(std::iter::repeat_n('\\', backslashes));
                    line.push('"');
                }
                backslashes = 0;
            }
            line.push(c);
        }
        if quote {
            line.extend(std::iter::repeat_n('\\', backslashes));
            line.push('"');
        }
    }
    line
}

/// Spawn a dedicated PTY reader thread that processes output and updates the
/// data_version counter. Exits cleanly after 200 consecutive zero-byte reads
/// (indicating the PTY pipe is closed) or on any I/O error.
///
/// Uses an 8KB read buffer (down from 64KB) to reduce mutex hold time during
/// `parser.process()`, which improves DumpState latency under heavy output.

/// Scan raw ConPTY output for DECSCUSR cursor shape sequences (`\x1b[N q`).
/// Returns the last cursor shape value found, or None.
///
/// We accept all DECSCUSR cursor shape values (0-6) from child processes.
/// Value 0 resets to default, 1-2 = block, 3-4 = underline, 5-6 = bar.
fn scan_cursor_shape(data: &[u8]) -> Option<u8> {
    let mut last_shape: Option<u8> = None;
    let mut i = 0;
    while i < data.len() {
        if data[i] == 0x1b && i + 1 < data.len() && data[i + 1] == b'[' {
            let mut j = i + 2;
            let mut param: u8 = 0;
            while j < data.len() && data[j].is_ascii_digit() {
                param = param.saturating_mul(10).saturating_add(data[j] - b'0');
                j += 1;
            }
            // Check for SP q (space 0x20 + 'q') = DECSCUSR
            if j + 1 < data.len() && data[j] == b' ' && data[j + 1] == b'q' {
                if param <= 6 {
                    last_shape = Some(param);
                }
                i = j + 2;
                continue;
            }
        }
        i += 1;
    }
    last_shape
}

/// Returns true if `data` contains the RMCUP sequence (ESC[?1049l).
fn scan_rmcup(data: &[u8]) -> bool {
    const RMCUP: &[u8] = b"\x1b[?1049l";
    data.windows(RMCUP.len()).any(|w| w == RMCUP)
}

const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
/// The shared head of `ESC[?2026h` and `ESC[?2026l`.
const SYNC_MARKER_HEAD: &[u8] = b"\x1b[?2026";
/// tmux gives up on an unterminated synchronized update after one second
/// (screen-write.c, screen_write_start_sync).
const SYNC_TIMEOUT: Duration = Duration::from_secs(1);
/// Bound on what one unterminated update may hold back.
const SYNC_MAX_HELD: usize = 4 * 1024 * 1024;

/// Next `ESC[?2026h` (true) or `ESC[?2026l` (false) at or after `from`.
/// One ESC search per escape sequence, so a batch without any is one pass.
fn find_sync_marker(data: &[u8], from: usize) -> Option<(usize, bool)> {
    let n = SYNC_BEGIN.len();
    let mut i = from;
    while i + n <= data.len() {
        let p = i + data[i..].iter().position(|&c| c == 0x1b)?;
        if p + n > data.len() { return None; }
        if &data[p..p + n - 1] == SYNC_MARKER_HEAD {
            match data[p + n - 1] {
                b'h' => return Some((p, true)),
                b'l' => return Some((p, false)),
                _ => {}
            }
        }
        i = p + 1;
    }
    None
}

/// Synchronized output (DECSET 2026).  Once a program sends `ESC[?2026h`,
/// its output is held back until `ESC[?2026l` arrives or `SYNC_TIMEOUT`
/// expires, then released to the parser in one batch.  Without this the
/// render path can snapshot a half-drawn frame, which shows up as a flashing
/// cursor and torn redraws while a TUI such as Claude Code repaints.
///
/// tmux keeps parsing and defers only its redraw to the outer terminal
/// (screen-write.c, MODE_SYNC).  A psmux client renders a full snapshot of
/// the parser, so holding the bytes is how the same frame atomicity is had
/// here.  The one thing that would otherwise change, a query inside the
/// update waiting a whole second for its reply, is handled by `feed`'s
/// `flush`.
///
/// A begin marker split across two reads is not detected (that frame is
/// simply not held); an end marker split across reads is, because each new
/// batch is scanned together with the last few held bytes.  Only new bytes
/// are scanned, so a flood inside an open update stays linear.
pub(crate) struct SyncGate {
    held: Vec<u8>,
    /// An update is open: everything from `held[0]` on is held.  `held` can
    /// be empty while open, after a query forced a release.
    open: bool,
    since: Instant,
}

impl SyncGate {
    pub(crate) fn new() -> Self {
        Self { held: Vec::new(), open: false, since: Instant::now() }
    }

    /// Whether a synchronized update is in progress (DECRQM 2026 answers 1).
    pub(crate) fn is_open(&self) -> bool { self.open }

    /// Time left before the open update must be released; `None` when none is open.
    pub(crate) fn time_left(&self, now: Instant) -> Option<Duration> {
        if !self.open { return None; }
        Some(SYNC_TIMEOUT.saturating_sub(now.saturating_duration_since(self.since)))
    }

    /// Everything still held, for a pane that is going away.
    pub(crate) fn take_all(&mut self) -> Vec<u8> {
        self.open = false;
        std::mem::take(&mut self.held)
    }

    /// Takes a new batch, returns the bytes the parser should process now.
    ///
    /// `flush` releases everything at once but leaves the update open: the
    /// batch carries a query (DA, DSR, CPR, DECRQM) the program is blocked
    /// on, and it will not send `ESC[?2026l` before it has the reply.  tmux
    /// answers such a query straight away because it never stops parsing.
    pub(crate) fn feed(&mut self, bytes: Vec<u8>, now: Instant, flush: bool) -> Vec<u8> {
        let mut out = Vec::new();
        if self.open && now.saturating_duration_since(self.since) >= SYNC_TIMEOUT {
            self.open = false;
            out = std::mem::take(&mut self.held);
        }
        if !self.open && find_sync_marker(&bytes, 0).is_none() {
            if out.is_empty() { return bytes; }
            out.extend_from_slice(&bytes);
            return out;
        }
        let (mut data, scan_from) = if self.held.is_empty() {
            (bytes, 0)
        } else {
            let from = self.held.len().saturating_sub(SYNC_BEGIN.len() - 1);
            let mut d = std::mem::take(&mut self.held);
            d.extend_from_slice(&bytes);
            (d, from)
        };
        let mut open_at = if self.open { Some(0) } else { None };
        let mut i = scan_from;
        while let Some((p, begin)) = find_sync_marker(&data, i) {
            if begin {
                if open_at.is_none() {
                    open_at = Some(p);
                    self.since = now;
                }
            } else {
                open_at = None;
            }
            i = p + SYNC_BEGIN.len();
        }
        self.open = match open_at {
            Some(_) if flush => true,
            Some(at) if data.len() - at <= SYNC_MAX_HELD => {
                // Keep the buffer itself. `split_off(0)` would hand it back
                // but allocate an empty one of the same capacity in its place,
                // so every batch of an open update paid for a block as large
                // as everything already held: quadratic in the flood.
                self.held = if at == 0 { std::mem::take(&mut data) } else { data.split_off(at) };
                true
            }
            _ => false,
        };
        if out.is_empty() { return data; }
        out.extend_from_slice(&data);
        out
    }
}

/// Returns true if `data` contains a Cursor Position Request (ESC[6n).
/// ConPTY children (e.g. pwsh) emit this at startup and after session events
/// such as lock/unlock.  The host must respond with ESC[row;colR or the
/// child blocks indefinitely.
fn scan_cpr_query(data: &[u8]) -> bool {
    const CPR: &[u8] = b"\x1b[6n";
    data.contains(&0x1b) && data.windows(CPR.len()).any(|w| w == CPR)
}

/// Issue #597: the terminal name and version psmux reports for XTVERSION
/// (`CSI > q`, xterm's "what terminal are you?" round trip).
///
/// psmux presents a tmux identity to everything inside a pane: `$TMUX` and
/// `$TMUX_PANE` are set, `psmux -V` prints `tmux <version>` first, and the
/// command surface is tmux's.  Programs that key off XTVERSION are keying off
/// the same identity, so the reply spells `tmux`, exactly like tmux's own
/// `input_reply(ictx, 1, "\033P>|tmux %s\033\\", getversion())` (input.c
/// INPUT_CSI_XDA).  `PSMUX_XTVERSION_NAME` overrides the name for anyone who
/// would rather be announced as `psmux`.
pub fn xtversion_reply() -> String {
    let name = std::env::var("PSMUX_XTVERSION_NAME")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "tmux".to_string());
    format!("\x1bP>|{} {}\x1b\\", name.trim(), crate::types::VERSION)
}

/// The DECRQSS reply for the cursor style: the style the program set with
/// DECSCUSR, else the `cursor-style` option's, 0 to 6, as tmux picks it
/// (`input_handle_decrqss`, input.c:2571-2602 at tag 3.8).
///
/// The form is the VT510's DECRPSS, `DCS 1 $ r Ps SP q ST`: the setting is
/// "all the characters in the control function, except the CSI", which for
/// `CSI 2 SP q` is `2 SP q`. tmux writes `DCS 1 $ r SP q Ps SP q ST`
/// (input.c:2609), the query's own `SP q` before the number, which a reader
/// of the standard form, psmux's own `parse_decrqss_cursor_style` among them,
/// takes for an empty number, so for 0.
pub(crate) fn cursor_style_reply(style: u8) -> String {
    let ps = if style == 0 { crate::rendering::configured_cursor_code() } else { style };
    format!("\x1bP1$r{ps} q\x1b\\")
}

/// The DECRQSS reply for any other setting, which tmux does not report:
/// `DCS 0 $ r ST` (input.c:2612-2615 at tag 3.8).
pub(crate) const UNKNOWN_SETTING_REPLY: &str = "\x1bP0$r\x1b\\";

// ─── Issue #597: DA1, DA2, DSR and DECRQM, answered by psmux like tmux ───
//
// The inbox Windows console host answers these four itself and never forwards
// them, which is why psmux never needed to: a PSMUX_PANE_RAW capture of a pane
// on build 26200 contains no `ESC[c` at all, only the XTVERSION query conhost
// does not know.
//
// A console host that forwards them instead breaks two ways at once, both
// measured on 26200 with the `Microsoft.Windows.Console.ConPTY` 1.24 package
// loaded through `PSMUX_CONPTY_DIR`:
//
//   * OpenConsole 1.24 opens every pane by writing `ESC[1t ESC[c` toward psmux
//     and then parks the child inside its console connect until the DA1 answer
//     arrives.  With nobody answering, that is a fixed timeout of about three
//     seconds on every single pane launch (prompt visible at 3777 / 3747 /
//     3799 ms against 629 / 676 / 627 ms on the inbox host).
//   * A program inside the pane that asks DA1, DA2 or DECRQM gets zero bytes
//     back and falls through to whatever it does for a featureless terminal.
//
// tmux answers all of them from its own parser, so psmux answering them is
// parity rather than invention.  Citations, tmux next-3.8 `input.c` in
// the tmux source tree:
//
//   input.c:1581-1595  INPUT_CSI_DA        -> input_reply(ictx, 1, "\033[?1;2c"),
//                                             "\033[?1;2;4c" when built with
//                                             sixel (ENABLE_SIXEL, 1587-1590
//                                             in tmux 3.8), which psmux is
//   input.c:1597-1608  INPUT_CSI_DA_TWO    -> input_reply(ictx, 1, "\033[>84;0;0c")
//   input.c:1722-1737  INPUT_CSI_DSR       -> "\033[0n" for 5,
//                                             "\033[%u;%uR" for 6
//   input.c:1650-1721  INPUT_CSI_QUERY_PRIVATE
//                                          -> "\033[?%d;%d$y", the mode table
//   input.c:1637-1649  INPUT_CSI_QUERY     -> "\033[%d;%d$y" (ANSI modes)
//   input.c:2123-2217  input_csi_dispatch_winops: `ESC[1t` falls in the
//                      `case 1:` arm that only `break`s, so tmux does NOT
//                      answer XTWINOPS 1 and neither does psmux.
//
// Two of those tmux cases are already psmux's and stay untouched here:
// `CSI 6 n` is answered by the CPR responder (`CprScanner` plus
// `helpers::drain_cpr_pending`, which reports the pane's real cursor), and
// `CSI ? 996 n` is answered by the colour path.  Answering either a second
// time here would hand the asking program a duplicate reply, so ordered
// query capture deliberately skips both.

/// A device query psmux answers itself when the console host forwards it.
pub(crate) use vt100::TerminalQuery as DeviceQuery;

/// What a reply reads from the pane outside its parser: the pane's size, its
/// default colours, and whether its `SyncGate` holds a synchronized update
/// open.
///
/// Sampled under the parser lock immediately after the batch carrying the
/// query has been processed. A DECRQM of any other mode carries its value as
/// the parser met it (`vt100::TerminalQuery::DecrqmPrivate`), so a mode set
/// and reset again in the same write is answered as it stood at the query,
/// as tmux answers it.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DecrqmState {
    /// A synchronized update (DECSET 2026) is open in the pane's `SyncGate`.
    pub synchronized_output: bool,
    /// The pane's size in cells, for the XTWINOPS size reports (issue #841).
    pub rows: u16,
    pub cols: u16,
    /// The pane's own default colours (`Screen::default_foreground`), for
    /// the replies that go in for a query the console host dropped.
    pub default_fg: Option<(u8, u8, u8)>,
    pub default_bg: Option<(u8, u8, u8)>,
}

impl DecrqmState {
    fn from_screen(s: &vt100::Screen) -> Self {
        Self {
            synchronized_output: false,
            rows: s.size().0,
            cols: s.size().1,
            default_fg: s.default_foreground(),
            default_bg: s.default_background(),
        }
    }
}

/// A private mode's DECRQM value that the parser leaves to psmux.
///
/// 2026 (synchronized output) answers like tmux (`MODE_SYNC ? 1 : 2`,
/// input.c:1710-1712 at tag 3.8). The parser thread holds a pane's output
/// between `ESC[?2026h` and `ESC[?2026l` (see `SyncGate`), so this is 1 while
/// an update is open and 2 otherwise. Only a console host that forwards the
/// query lets psmux answer it: OpenConsole via PSMUX_CONPTY_DIR, and the
/// Windows 10 inbox host (build 19045). The inbox host on 26200 answers 0
/// itself and swallows the query.
///
/// 12 (the cursor blink), when the program set neither a cursor shape nor a
/// blink, is the `cursor-style` option's blink, as in tmux (input.c:1666-1680
/// at tag 3.8): 1 for the blinking styles 1, 3 and 5, else 2.
fn host_decrqm_value(mode: u16, st: &DecrqmState) -> u8 {
    let onoff = |b: bool| if b { 1u8 } else { 2u8 };
    match mode {
        2026 => onoff(st.synchronized_output),
        12 => onoff(matches!(crate::rendering::configured_cursor_code(), 1 | 3 | 5)),
        _ => 0,
    }
}

/// What a batch did to the pane's light or dark, under the parser lock: a
/// mark (`CSI ? 2031 h`, `OSC 11`, `OSC 111`) on a pane that asked for the
/// reports has the server loop look (crate::pane_theme), and a `CSI ? 996 n`
/// reply counts as told, as tmux's `input_report_current_theme` records it
/// (input.c:3723-3745 at tag 3.8).
pub(crate) fn note_theme(screen: &mut vt100::Screen, queries: &[DeviceQuery]) {
    let changed = screen.take_theme_changed();
    if !screen.theme_updates() {
        return;
    }
    if changed {
        crate::pane_theme::request_check();
    }
    let asked = queries.iter().rev().find_map(|q| match *q {
        DeviceQuery::ColourScheme { background } => Some(background),
        _ => None,
    });
    if let Some(background) = asked {
        let host = crate::types::shared_host_colors();
        screen.set_last_theme(crate::pane_theme::is_dark(&host, background));
    }
}

/// Fixed OSC 7501 capability reply or tmux-compatible device reply.
/// Empty for a zero-mode DECRQM, matching tmux's `if (m > 0)` guard.
pub(crate) fn device_reply(q: DeviceQuery, st: &DecrqmState) -> String {
    match q {
        DeviceQuery::ProgramStatus => vt100::PROGRAM_STATUS_REPLY.to_string(),
        // tmux built with sixel lists it (input.c:1587-1590 in tmux 3.8). The
        // answer reaches a pane only through an OpenConsole, which is also
        // the only host that passes a pane's sixel on to psmux, and programs
        // such as yazi pick sixel over text only when it is listed.
        DeviceQuery::Da1 => "\x1b[?1;2;4c".to_string(),
        DeviceQuery::Da2 => "\x1b[>84;0;0c".to_string(),
        DeviceQuery::DsrStatus => "\x1b[0n".to_string(),
        DeviceQuery::DecrqmPrivate { mode, value } if mode > 0 => {
            format!("\x1b[?{mode};{}$y", value.unwrap_or_else(|| host_decrqm_value(mode, st)))
        }
        DeviceQuery::DecrqmAnsi { mode, value } if mode > 0 => format!("\x1b[{mode};{value}$y"),
        DeviceQuery::WindowReport(op) => window_report(op, st.rows, st.cols),
        _ => String::new(),
    }
}

/// Whether the pane's console host passes on both a program's colours
/// (`OSC 10`, `OSC 11` and `OSC 12`) and their resets, so they can be taken.
/// See the reader thread.
fn program_colours_reach_psmux() -> bool {
    #[cfg(windows)]
    {
        crate::input::pane_host_is_supplied()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// The reply to `OSC 12 ; ?`, in the form tmux's `input_osc_colour_reply`
/// writes (input.c:2898 at tag 3.8), ended the way the query was.
pub(crate) fn cursor_colour_reply((r, g, b): (u8, u8, u8), bel: bool) -> String {
    format!(
        "\x1b]12;rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{}",
        if bel { "\x07" } else { "\x1b\\" }
    )
}

/// The colour registers an XTSMGRAPHICS reports, tmux's
/// `SIXEL_COLOUR_REGISTERS` (tmux.h:4254 in tmux 3.8).
const SIXEL_COLOUR_REGISTERS: u32 = 1024;

/// The reply to an XTSMGRAPHICS. tmux answers it itself, without asking the
/// outer terminal (`input_csi_dispatch_sm_graphics`, input.c:2103 in tmux
/// 3.8): reading, resetting or reading the maximum of the colour registers
/// succeeds, and anything else is a failure carrying the value asked.
///
/// `sixel` says whether the pane's programs were told sixel is there. A pane
/// on a console host that answers DA1 itself, as the inbox one does, gets a
/// list without sixel and its sixel is dropped before psmux sees it, so there
/// every one is a failure rather than a limit nothing could use.
fn graphics_reply(item: i32, action: i32, value: i32, sixel: bool) -> String {
    if sixel && item == 1 && matches!(action, 1 | 2 | 4) {
        format!("\x1b[?{item};0;{SIXEL_COLOUR_REGISTERS}S")
    } else {
        format!("\x1b[?{item};3;{value}S")
    }
}

/// Issue #841: the XTWINOPS size reports, in the form tmux's
/// `input_csi_dispatch_winops` (input.c:2163-2186 in tmux 3.8) writes them.
///
/// The cell is the one the pane lays sixel images out in,
/// `vt100::image::DEFAULT_CELL_PX`, 10 by 20 pixels as the pane's
/// OpenConsole lays them out.  tmux answers with the cell it parses images
/// in too (`w->xpixel`, input.c:2654), so a program that sizes an image from
/// this answer gets the cells it expects.
///
/// For tmux nested in a pane the one that matters is `CSI 14 t`.  tmux 3.8
/// sends `CSI 18 t CSI 14 t` to its outer terminal whenever the tty reports
/// no pixel size (tty.c:146-150, always the case for a pty under WSL) and
/// keeps `TTY_WINSIZEQUERY` set until the `CSI 4 ; h ; w t` answer arrives
/// (tty-keys.c:732).  While that flag is
/// set every lone Escape is held for 500 ms whatever `escape-time` says
/// (tty-keys.c:980-987).  The inbox console host answers `CSI 18 t` itself
/// but forwards `CSI 14 t` to psmux, so with nobody answering it, tmux nested
/// in a psmux pane delivered every Escape half a second late, forever.
///
/// The text area reports `CSI 18 t` and `CSI 19 t` are answered with the
/// pane's rows and columns, as tmux does.  They reach psmux only when the
/// host leaves them unanswered: the inbox console host answers them itself
/// and does not forward them, but an OpenConsole forwards them with no
/// answer.  chafa asks `CSI 18 t` before `CSI 14 t` and, with no answer,
/// sizes its image for 80 by 24 cells, so in a smaller pane the image ran
/// past the pane's edges.
fn window_report(op: u16, rows: u16, cols: u16) -> String {
    let (rows, cols) = (u32::from(rows), u32::from(cols));
    let (xpixel, ypixel) = vt100::image::DEFAULT_CELL_PX;
    match op {
        14 => format!("\x1b[4;{};{}t", rows * ypixel, cols * xpixel),
        15 => format!("\x1b[5;{};{}t", rows * ypixel, cols * xpixel),
        16 => format!("\x1b[6;{};{}t", ypixel, xpixel),
        18 => format!("\x1b[8;{};{}t", rows, cols),
        19 => format!("\x1b[9;{};{}t", rows, cols),
        _ => String::new(),
    }
}

/// The sixteen ANSI colours of a pane's own palette (OSC 4, issue #685).
pub(crate) fn palette16(screen: &vt100::Screen) -> [Option<(u8, u8, u8)>; 16] {
    let mut entries: [Option<(u8, u8, u8)>; 16] = [None; 16];
    for (i, slot) in entries.iter_mut().enumerate() {
        *slot = screen.palette_entry(u8::try_from(i).unwrap_or(0));
    }
    entries
}

/// Where a reply goes when it cannot be injected into the child's console:
/// the way it went before every reply was injected in query order, so a
/// failed injection loses nothing it did not lose before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplyFallback {
    /// Down the pane's PTY input, written by the server loop
    /// (`types::push_device_reply`).  A CSI reply arrives intact that way.
    Pipe,
    /// To the server loop's colour path (issue #473) as this
    /// `color_query_pending` bit, which writes the scheme reply down the PTY
    /// and tries the OSC replies again.
    Colour(u32),
    /// Nothing else carries it, so it is logged as lost: a DCS written to a
    /// pane's input pipe arrives as a bare ESC with its body eaten (#597).
    Lost(&'static str),
    /// The clipboard's reply (`OSC 52 ; ?`), which only the server loop can
    /// give, from its paste buffers or the system clipboard as its options
    /// say: the batch holding it goes there (crate::clipboard_read), which
    /// puts the reply in or leaves it out and delivers the batch. Once in,
    /// it is lost if it cannot be injected, as an OSC is.
    Clipboard { selection: u8, bel: bool },
}

/// One reply to one query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PaneReply {
    pub text: String,
    pub fallback: ReplyFallback,
    /// The console host asked, not the child, so the reply goes down the
    /// PTY and never into the child's console.  The console host is the
    /// conhost or OpenConsole between psmux and the child, not the outer
    /// terminal that `HostColors` describes.
    pub console_host: bool,
}

/// The replies to one batch's queries, one per query in the order they were
/// asked, the way tmux answers each query as its parser meets it
/// (`input_reply`, input.c:1176-1193 in tmux 3.8).  `colours` are the outer
/// terminal's, as its client reported them; a palette query carries the
/// pane's own entry as it stood at the query, which wins (issue #685).
///
/// The first DA1 a pane sees is the console host's own, and
/// `console_host_da1_open` says it is still to come.  OpenConsole opens every
/// pane by writing `ESC[1t ESC[c` and parks the child in its console connect
/// until the DA1 answer arrives on the input pipe, so that answer has to go
/// down the PTY; trying the child's console first never succeeded, as the
/// injection is refused (the console is not reading VT input yet) or the
/// attach fails, and only put the answer off.  The child cannot ask anything
/// before it is connected, so its own DA1 is never the first one, and the
/// inbox console host answers a program's DA1 itself and never passes one on.
/// So once it is no longer open, this pane's programs get psmux's DA1 reply,
/// which lists sixel, and an XTSMGRAPHICS is answered to match.
///
/// The one reply nobody asked for is the Copilot CLI colour burst's (issue
/// #473): it asks `?996n`, OSC 10, OSC 11 and OSC 4 for 0 to 15 together and
/// waits for all of them, but the inbox console host drops the OSC 10 and 11
/// queries.  So when index 0 is asked and the batch did not ask for the
/// foreground or the background itself, that reply goes in just before the
/// index 0 one, where the burst asked for it.
pub(crate) fn pane_replies(
    queries: &[DeviceQuery],
    st: &DecrqmState,
    colours: &crate::types::HostColors,
    console_host_da1_open: &mut bool,
) -> Vec<PaneReply> {
    use crate::server::helpers::{background_reply, foreground_reply, palette_reply, pane_colour_reply, scheme_reply};
    use crate::types::{COLOR_QUERY_BG, COLOR_QUERY_FG, COLOR_QUERY_SCHEME};
    let colour = |text: Option<String>, bit: u32| {
        text.map(|text| PaneReply { text, fallback: ReplyFallback::Colour(bit), console_host: false })
    };
    // The pane's own colour, its styles' or its program's, wins over the
    // outer terminal's. The server loop's colour path knows only the outer
    // terminal's, so a reply with the pane's has nowhere else to go.
    let own = |n: u8, rgb, bel, kind| PaneReply {
        text: pane_colour_reply(n, rgb, bel),
        fallback: ReplyFallback::Lost(kind),
        console_host: false,
    };
    let fg = |bel, pane: Option<(u8, u8, u8)>| match pane {
        Some(rgb) => Some(own(10, rgb, bel, "OSC 10")),
        None => colour(foreground_reply(colours, bel), COLOR_QUERY_FG),
    };
    let bg = |bel, pane: Option<(u8, u8, u8)>| match pane {
        Some(rgb) => Some(own(11, rgb, bel, "OSC 11")),
        None => colour(background_reply(colours, bel), COLOR_QUERY_BG),
    };
    let asked_fg = queries.iter().any(|q| matches!(q, DeviceQuery::ForegroundColour { .. }));
    let asked_bg = queries.iter().any(|q| matches!(q, DeviceQuery::BackgroundColour { .. }));
    let mut burst = !asked_fg || !asked_bg;
    let mut out = Vec::with_capacity(queries.len());
    for &q in queries {
        let reply = match q {
            DeviceQuery::Xtversion => Some(PaneReply {
                text: xtversion_reply(),
                fallback: ReplyFallback::Lost("XTVERSION"),
                console_host: false,
            }),
            // A DCS reply written to the pane's input pipe loses its body
            // (#597), so a failed injection loses it, as XTVERSION's does.
            DeviceQuery::CursorStyle { style } => Some(PaneReply {
                text: cursor_style_reply(style),
                fallback: ReplyFallback::Lost("DECRQSS"),
                console_host: false,
            }),
            DeviceQuery::UnknownSetting => Some(PaneReply {
                text: UNKNOWN_SETTING_REPLY.to_string(),
                fallback: ReplyFallback::Lost("DECRQSS"),
                console_host: false,
            }),
            // The colour path answers with the outer terminal's colours
            // alone, so a reply the pane's own background changed goes to
            // the pipe, which carries a CSI intact.
            DeviceQuery::ColourScheme { background } => {
                let text = scheme_reply(colours, background);
                if text == scheme_reply(colours, None) {
                    colour(Some(text), COLOR_QUERY_SCHEME)
                } else {
                    Some(PaneReply { text, fallback: ReplyFallback::Pipe, console_host: false })
                }
            }
            DeviceQuery::ForegroundColour { colour, bel } => fg(bel, colour),
            DeviceQuery::BackgroundColour { colour, bel } => bg(bel, colour),
            DeviceQuery::PaletteColour { index, own, bel } => {
                let i = usize::from(index);
                if i == 0 && burst {
                    // The burst's own OSC 10 and 11 never arrived, so they
                    // end the way its palette query did, with the pane's
                    // colours as the batch left them.
                    burst = false;
                    if !asked_fg { out.extend(fg(bel, st.default_fg)); }
                    if !asked_bg { out.extend(bg(bel, st.default_bg)); }
                }
                let text = palette_reply(i, colours, own, bel);
                if i < 16 {
                    colour(text, 1 << i)
                } else {
                    // The colour path's bits hold only the sixteen ANSI
                    // colours; this index always has a reply (the pane's
                    // entry or the xterm table), so only a failed injection
                    // loses it.
                    text.map(|text| PaneReply { text, fallback: ReplyFallback::Lost("OSC 4"), console_host: false })
                }
            }
            // The program's colour, then the `cursor-colour` default, as the
            // parser met the query; with neither there is no reply, as in
            // tmux (input.c:3168-3176 at tag 3.8). It is psmux's own answer,
            // so only a failed injection loses it.
            DeviceQuery::CursorColour { colour, bel } => colour.map(|rgb| PaneReply {
                text: cursor_colour_reply(rgb, bel),
                fallback: ReplyFallback::Lost("OSC 12"),
                console_host: false,
            }),
            DeviceQuery::Clipboard { selection, bel } => Some(PaneReply {
                text: String::new(),
                fallback: ReplyFallback::Clipboard { selection, bel },
                console_host: false,
            }),
            DeviceQuery::GraphicsAttribute { item, action, value } => Some(PaneReply {
                text: graphics_reply(item, action, value, !*console_host_da1_open),
                fallback: ReplyFallback::Pipe,
                console_host: false,
            }),
            _ => {
                let console_host = q == DeviceQuery::Da1 && std::mem::take(console_host_da1_open);
                Some(device_reply(q, st))
                    .filter(|text| !text.is_empty())
                    .map(|text| PaneReply { text, fallback: ReplyFallback::Pipe, console_host })
            }
        };
        out.extend(reply);
    }
    out
}

/// Deliver one batch's replies: the child's with one injection, in order,
/// and the console host's down the PTY.  When the injection fails, or there
/// is no child pid to inject into, each of the child's replies goes its
/// `ReplyFallback` way, the PTY ones in order with the console host's.
/// Returns true when anything was left for the server loop to write, so the
/// caller wakes it again.
pub(crate) fn deliver_replies(
    pane_id: usize,
    child_pid: Option<u32>,
    replies: &[PaneReply],
    color_query_pending: &std::sync::atomic::AtomicU32,
) -> bool {
    let text: String = replies.iter().filter(|r| !r.console_host).map(|r| r.text.as_str()).collect();
    let delivered = !text.is_empty() && match child_pid {
        Some(pid) => crate::platform::mouse_inject::send_vt_reply(pid, &text),
        None => false,
    };
    let mut pipe: Vec<u8> = Vec::new();
    let mut bits: u32 = 0;
    for r in replies {
        if r.console_host {
            pipe.extend_from_slice(r.text.as_bytes());
            continue;
        }
        if delivered { continue; }
        match r.fallback {
            ReplyFallback::Pipe => pipe.extend_from_slice(r.text.as_bytes()),
            ReplyFallback::Colour(bit) => bits |= bit,
            ReplyFallback::Lost(kind) => {
                crate::platform::mouse_inject::log_lost_reply(child_pid, kind, r.text.len());
            }
            ReplyFallback::Clipboard { .. } => {
                crate::platform::mouse_inject::log_lost_reply(child_pid, "OSC 52", r.text.len());
            }
        }
    }
    let queued = !pipe.is_empty() || bits != 0;
    crate::types::push_device_reply(pane_id, pipe);
    if bits != 0 {
        color_query_pending.fetch_or(bits, Ordering::AcqRel);
        crate::types::COLOR_QUERY_PENDING.store(true, Ordering::Release);
    }
    queued
}

// Test adapter exercises the same query capture used by the parser thread.
#[cfg(test)]
pub(crate) fn scan_device_queries(data: &[u8]) -> Vec<DeviceQuery> {
    DeviceQueryScanner::new().scan(data)
}

#[cfg(test)]
pub(crate) struct DeviceQueryScanner {
    parser: vt100::Parser,
}

#[cfg(test)]
impl DeviceQueryScanner {
    pub(crate) fn new() -> Self {
        let mut parser = vt100::Parser::default();
        parser.screen_mut().capture_queries(true);
        parser.screen_mut().set_program_status_enabled(true);
        Self { parser }
    }

    pub(crate) fn scan(&mut self, batch: &[u8]) -> Vec<DeviceQuery> {
        self.parser.process(batch);
        self.parser.screen_mut().take_queries()
    }
}

/// Detects ESC[6n across batch boundaries. The parser thread scans output in
/// coalesced batches; a cursor-position request split across two batches is
/// invisible to the per-batch `scan_cpr_query` (no carry-over), so `cpr_pending`
/// is never set, the reply is never written, and whatever issued the request
/// waits for it forever. The asker can be pwsh after a lock/unlock, or conhost
/// at pane startup (PSUEDOCONSOLE_INHERIT_CURSOR) -- in that case the pane's
/// child hangs permanently in ConsoleCreateConnectionObject, before any user
/// code runs (reproduced deterministically: split the request and the per-batch
/// scan misses it, the pane never starts on an idle machine). This scanner
/// carries the last KEEP bytes between batches (one less than the sequence
/// length -- the most a boundary can hide) and rescans the boundary region, so
/// a split query is still detected.
struct CprScanner {
    tail: Vec<u8>,
}

impl CprScanner {
    /// One less than the query length: a 4-byte sequence not contained in a
    /// single batch has at most 3 bytes on either side of the boundary.
    const KEEP: usize = 3;

    fn new() -> Self {
        Self {
            tail: Vec::with_capacity(Self::KEEP),
        }
    }

    fn scan(&mut self, batch: &[u8]) -> bool {
        let mut hit = scan_cpr_query(batch);
        if !hit && !self.tail.is_empty() {
            // A match crossing the boundary has ≤KEEP bytes in the tail and
            // ≤KEEP bytes at the start of this batch.
            let mut boundary = self.tail.clone();
            boundary.extend_from_slice(&batch[..batch.len().min(Self::KEEP)]);
            hit = scan_cpr_query(&boundary);
        }
        if batch.len() >= Self::KEEP {
            self.tail.clear();
            self.tail.extend_from_slice(&batch[batch.len() - Self::KEEP..]);
        } else {
            self.tail.extend_from_slice(batch);
            let excess = self.tail.len().saturating_sub(Self::KEEP);
            self.tail.drain(..excess);
        }
        hit
    }
}

// TODO: The 8 Arc parameters below should be grouped into a `ReaderSignals`
// struct the next time a new signal is added, to keep the call-site manageable.
pub fn spawn_reader_thread(
    mut reader: Box<dyn std::io::Read + Send>,
    term_reader: Arc<Mutex<vt100::Parser>>,
    dv_writer: Arc<std::sync::atomic::AtomicU64>,
    cursor_shape: Arc<std::sync::atomic::AtomicU8>,
    bell_pending: Arc<std::sync::atomic::AtomicBool>,
    cpr_pending: Arc<std::sync::atomic::AtomicBool>,
    color_query_pending: Arc<std::sync::atomic::AtomicU32>,
    output_ring: Arc<Mutex<std::collections::VecDeque<u8>>>,
    pane_id: usize,
    child_pid: Option<u32>,
) {
    // ── Issue #246: split the old single reader thread into two threads ──
    //
    // The old code did `reader.read() → parser.lock() → parser.process(chunk)
    // → drop lock` for each chunk individually. When a TUI (Ink, PSReadLine,
    // pwsh-in-docker, etc.) emits a logical frame larger than the 64KB read
    // buffer — or when ConPTY/docker stdio splits a smaller frame across
    // multiple reads — the snapshot path in src/layout.rs could win the race
    // for the parser mutex BETWEEN two of those reads, serializing a partial
    // mid-frame state (typically: `ESC[2K` cleared a row but only some
    // `CUP+text` spans had landed). That partial state was rendered on the
    // client as the visible "sparse cells" / "remnant characters" artifact.
    //
    // Fix:
    //   • Reader thread: tight loop, ONLY does reader.read() and pushes raw
    //     bytes into a staging buffer. Never touches the parser mutex, so
    //     reads cannot be starved by snapshot work.
    //   • Parser thread: waits for staged bytes, then ADAPTIVELY coalesces:
    //     sleeps 1ms; if more bytes arrived, sleeps again; hard cap 8ms total.
    //     Then locks the parser ONCE and processes the entire batch
    //     atomically. Multi-chunk frames that arrive within the coalescing
    //     window land as a single unit — the snapshot can no longer observe
    //     a partial frame.
    //
    // Latency cost: 1ms minimum between byte arrival and render for streaming
    // output, capped at 8ms for sustained streams. Imperceptible to humans
    // and well below the 50ms keystroke-echo threshold.
    const COALESCE_TICK_MS: u64 = 1;
    const COALESCE_MAX_MS: u128 = 8;
    /// Batches this small are echoes, not frames: parse them straight away
    /// instead of paying a coalescing tick. Measured with
    /// tests/probe_run.ps1: a pwsh echo arrives as a 62 byte chunk.
    const ECHO_CHUNK_MAX: usize = 1024;

    let staging: Arc<(Mutex<Vec<u8>>, Condvar)> = Arc::new((Mutex::new(Vec::with_capacity(131072)), Condvar::new()));
    let reader_done: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));

    // ── Reader thread: pure I/O, no parser lock ──
    let staging_r = staging.clone();
    let reader_done_r = reader_done.clone();
    let output_ring_r = output_ring.clone();
    thread::spawn(move || {
        // TEST-ONLY (PSMUX_TEST_READER_DELAY_MS): hold off this reader's first
        // read by a fixed duration. The reader is what drains conhost's startup
        // ESC[6n cursor-position request; with PSEUDOCONSOLE_INHERIT_CURSOR set,
        // conhost will not service the child's console connection until that
        // request is read and answered, so delaying the reader stalls the child
        // in ConsoleCreateConnectionObject for the duration -- the exact race
        // otherwise hit only under concurrent load. Without the flag conhost
        // issues no such request, so the delay only postpones psmux's parse of
        // the pane while the child comes up promptly. Placed here, not in
        // create_window, so it delays only the reader and not window
        // registration. Inert unless the env var is set; compiled out of release
        // builds. REMOVE with tests/test_first_pane_cpr_hang.ps1.
        #[cfg(debug_assertions)]
        {
            if let Ok(ms) = std::env::var("PSMUX_TEST_READER_DELAY_MS") {
                if let Ok(ms) = ms.parse::<u64>() {
                    if ms > 0 { thread::sleep(Duration::from_millis(ms)); }
                }
            }
        }
        let mut local = vec![0u8; 65536];
        let mut zero_reads: u32 = 0;
        let mut passthrough_unwrapper = crate::tmux_passthrough_unwrap::TmuxPassthroughUnwrapper::new();
        loop {
            match reader.read(&mut local) {
                Ok(n) if n > 0 => {
                    zero_reads = 0;
                    crate::pty_trace::mark("r", pane_id, &local[..n]);
                    // Push raw bytes into staging (no parser lock involved).
                    // Every query in them, the colour and XTVERSION ones
                    // included, is found and answered by the parser thread,
                    // in the order the queries were asked (`pane_replies`).
                    // They used to be answered here, straight off the read,
                    // while DA1, DSR and DECRQM went down the PTY from the
                    // server loop, so the two kinds raced (issue #930); one
                    // place answering them all costs nothing measurable, as
                    // the time goes on the injection itself.
                    let (lock, cv) = &*staging_r;
                    if let Ok(mut buf) = lock.lock() {
                        buf.extend_from_slice(&local[..n]);
                        cv.notify_one();
                    }
                    // Append raw output to ring buffer for control mode %output.
                    // This is independent of parser state and must stay live.
                    // While control clients consume it, a full ring holds
                    // this reader until the server loop takes the bytes
                    // instead of dropping the oldest (#875).
                    // tmux passthrough wrappers are unwrapped first: ConPTY
                    // drops their closing ESC \, which left iTerm2's tmux
                    // integration inside an unterminated DCS
                    // (see tmux_passthrough_unwrap).
                    let for_control = passthrough_unwrapper.feed(&local[..n]);
                    crate::control_ring::push(&output_ring_r, &for_control);
                    // Issue #440: tee raw pane output to any registered pipe-pane
                    // writer for this pane. The atomic gate keeps this a single
                    // relaxed load (no mutex) whenever nothing is being piped,
                    // which is the common case. When a writer's child has exited
                    // its pipe write fails; drop that entry and decrement the gate
                    // so the reader stops trying.
                    if crate::types::PIPE_PANE_COUNT.load(Ordering::Relaxed) > 0 {
                        crate::pipe_pane::tee_output(
                            &crate::types::PIPE_WRITERS, &crate::types::PIPE_PANE_COUNT,
                            pane_id, &local[..n],
                        );
                    }
                }
                Ok(_) => {
                    zero_reads += 1;
                    if zero_reads > 10 { break; }
                    thread::sleep(Duration::from_millis(1));
                }
                Err(_) => break,
            }
        }
        // Issue #440: this pane is gone. Drop any pipe-pane writer still bound
        // to it so the piped command sees EOF instead of blocking forever on a
        // stdin that will never fill, and keep the count gate in sync. pane_id
        // is monotonic and never reused, so this can only match this pane.
        if crate::types::PIPE_PANE_COUNT.load(Ordering::Relaxed) > 0 {
            if let Ok(mut writers) = crate::types::PIPE_WRITERS.lock() {
                let before = writers.len();
                writers.retain(|(id, _)| *id != pane_id);
                let removed = before - writers.len();
                if removed > 0 {
                    crate::types::PIPE_PANE_COUNT.fetch_sub(removed, Ordering::Relaxed);
                }
            }
        }
        // Signal end-of-stream and wake parser thread one last time so it
        // can drain remaining bytes and run the alt-screen cleanup.
        reader_done_r.store(true, Ordering::Release);
        let (_, cv) = &*staging_r;
        cv.notify_all();
    });

    // ── Parser thread: coalesces staged bytes, processes under one lock ──
    thread::spawn(move || {
        let mut cpr_scanner = CprScanner::new();
        let mut query_detector = vt100::QueryDetector::default();
        // Every query a pane asks is answered from THIS thread, in the order
        // the parser meets them (`pane_replies`), as tmux answers each one
        // from its parser.  A DECRQM answer has to report the pane's mode
        // state as of the bytes that carried the query, and here the state is
        // one lock away and already up to date.  Answering here costs no
        // latency worth having back: a probe is far under ECHO_CHUNK_MAX, so
        // it skips the coalescing wait, and measured from the read the
        // injection was done in 2 to 3 ms here and in the reader thread alike.
        // Query capture is armed per batch below, not once here, so a parser
        // put into this same mutex later is armed too.
        // Issue #685: the palette generation last mirrored into
        // `types::PANE_PALETTES`.  A fresh parser starts at 0 with an empty
        // palette, so a pane id reused by respawn-pane withdraws whatever the
        // previous child published the moment its successor writes anything.
        let mut published_palette_gen: u64 = u64::MAX;
        // DECSET 2026: output held back between `ESC[?2026h` and `ESC[?2026l`.
        let mut sync_gate = SyncGate::new();
        // The first DA1 of a pane is the console host's own, answered down
        // the PTY (`pane_replies`).
        let mut console_host_da1_open = true;
        // The inbox console host passes on the colours a program sets
        // (`OSC 10`, `OSC 11` and `OSC 12`) but drops their bare resets,
        // `OSC 110`, `OSC 111` and `OSC 112` (`PSMUX_PANE_RAW` on 26300 and
        // on 19045), so a colour taken from it would outlive the program.
        // Only a host that passes them all, OpenConsole, has them taken.
        let program_colours = program_colours_reach_psmux();
        loop {
            // Wait for at least one byte (or shutdown).
            {
                let (lock, cv) = &*staging;
                let mut buf = match lock.lock() {
                    Ok(g) => g,
                    Err(_) => break,
                };
                while buf.is_empty() {
                    if reader_done.load(Ordering::Acquire) {
                        // Reader is gone and nothing left to drain — exit
                        // after running alt-screen cleanup below.
                        drop(buf);
                        let held = sync_gate.take_all();
                        if let Ok(mut parser) = term_reader.lock() {
                            if !held.is_empty() {
                                parser.process(&held);
                                dv_writer.fetch_add(1, Ordering::Release);
                                crate::types::PTY_DATA_READY.store(true, Ordering::Release);
                            }
                            parser.screen_mut().program_status_mut().expire();
                            crate::types::PTY_DATA_READY.store(true, Ordering::Release);
                            crate::types::wake_server_loop();
                            if parser.screen().alternate_screen() {
                                parser.process(b"\x1b[?25h\x1b[?1049l");
                                cursor_shape.store(0, Ordering::Release);
                                dv_writer.fetch_add(1, Ordering::Release);
                                crate::types::PTY_DATA_READY.store(true, Ordering::Release);
                            }
                        }
                        return;
                    }
                    // A held synchronized update must be released on time even
                    // if the pane goes quiet; the gate below does the release.
                    let wait = match sync_gate.time_left(Instant::now()) {
                        Some(left) if left.is_zero() => break,
                        Some(left) => left.min(Duration::from_millis(100)),
                        None => Duration::from_millis(100),
                    };
                    let res = cv.wait_timeout(buf, wait);
                    buf = match res {
                        Ok((g, _)) => g,
                        Err(_) => return,
                    };
                }
                // First bytes are present — release the lock so the reader can
                // keep pushing while we run the adaptive coalescing wait.
            }

            // Adaptive coalescing: keep waiting in 1ms ticks while new bytes
            // are still arriving, hard-capped at 8ms total. This bridges
            // multi-chunk frames into a single atomic parser update.
            let coalesce_start = Instant::now();
            let mut last_len: usize = {
                let (lock, _) = &*staging;
                lock.lock().map(|b| b.len()).unwrap_or(0)
            };
            // A keystroke echo is tens of bytes and arrives as one chunk, so
            // there is no multi-chunk frame to bridge and nothing to tear.
            // Waiting a tick anyway cost a tick of keystroke-to-screen latency
            // on every character typed, which is the one place on the path
            // where it is most visible. Anything larger is a redraw that can
            // legitimately span chunks, and still gets the full adaptive wait.
            if last_len > ECHO_CHUNK_MAX {
                loop {
                    if coalesce_start.elapsed().as_millis() >= COALESCE_MAX_MS { break; }
                    thread::sleep(Duration::from_millis(COALESCE_TICK_MS));
                    let cur_len = {
                        let (lock, _) = &*staging;
                        lock.lock().map(|b| b.len()).unwrap_or(0)
                    };
                    if cur_len == last_len {
                        // No new bytes arrived in the last tick — frame boundary.
                        break;
                    }
                    last_len = cur_len;
                }
            }

            // Take the entire staged batch.
            let bytes = {
                let (lock, _) = &*staging;
                match lock.lock() {
                    Ok(mut buf) => std::mem::take(&mut *buf),
                    Err(_) => break,
                }
            };
            // The query scanners see every byte as it arrives, BEFORE the
            // synchronized output gate: a program that asks a question inside
            // an open update is blocked on the answer and will not close the
            // update first, so the gate must not sit on the question for its
            // one second timeout (PR #781).  A query releases what is held.
            let has_cpr_query = cpr_scanner.scan(&bytes);
            let program_status = crate::types::PROGRAM_STATUS_ENABLED.load(Ordering::Acquire);
            query_detector.set_program_status_enabled(program_status);
            let has_reply_request = query_detector.scan(&bytes);
            let flush = has_cpr_query || has_reply_request;
            let bytes = sync_gate.feed(bytes, Instant::now(), flush);
            if bytes.is_empty() { continue; }

            // Scan for cursor shape and RMCUP on the raw batch BEFORE
            // handing to vt100 parser (preserves prior ordering semantics).
            if let Some(shape) = scan_cursor_shape(&bytes) {
                cursor_shape.store(shape, Ordering::Release);
            }
            let rmcup = scan_rmcup(&bytes);
            let mut device_queries = Vec::new();

            // Issue #502 diagnostic: capture the exact pre-parse byte stream
            // when PSMUX_PANE_RAW=1. Off by default, one atomic load when off.
            crate::debug_log::pane_raw(&bytes);

            // Issue #597: the size and the synchronized update, sampled inside
            // the parser lock below. A DECRQM of any other mode carries the
            // value the parser met it with.
            let mut decrqm_state: Option<DecrqmState> = None;
            if let Ok(mut parser) = term_reader.lock() {
                parser.screen_mut().capture_queries(true);
                parser.screen_mut().set_program_status_enabled(program_status);
                parser.screen_mut().set_program_cursor_colour_enabled(program_colours);
                parser.screen_mut().set_program_default_colours_enabled(program_colours);
                parser.process(&bytes);
                device_queries = parser.screen_mut().take_queries();
                note_theme(parser.screen_mut(), &device_queries);
                if !device_queries.is_empty() {
                    let mut st = DecrqmState::from_screen(parser.screen());
                    st.synchronized_output = sync_gate.is_open();
                    decrqm_state = Some(st);
                }
                if parser.screen_mut().take_audible_bell() {
                    bell_pending.store(true, Ordering::Release);
                }
                // OSC 133 events, for the hooks the server loop runs.
                crate::shell_events::queue(pane_id, parser.screen_mut().take_shell_events());
                // Issue #685: mirror the low sixteen OSC 4 entries out for the
                // server loop's colour path, which answers when an injection
                // fails and cannot take this lock.  The generation check makes
                // this free for every pane that never sets a palette, and near
                // free for one that sets it once at startup the way conhost
                // does.
                let gen = parser.screen().palette_generation();
                if gen != published_palette_gen {
                    published_palette_gen = gen;
                    crate::types::publish_pane_palette(pane_id, palette16(parser.screen()));
                }
            }
            // When TUI sends RMCUP, reset cursor shape so it doesn't
            // persist from the exiting TUI app.
            if rmcup {
                cursor_shape.store(0, Ordering::Release);
            }
            // Signal the main loop to inject a CPR response (ESC[row;colR).
            // pwsh emits ESC[6n at startup and after session events such as
            // lock/unlock; the main loop writes the response via pane.writer.
            if has_cpr_query {
                cpr_pending.store(true, Ordering::Release);
                crate::types::CPR_DATA_PENDING.store(true, Ordering::Release);
            }
            dv_writer.fetch_add(1, Ordering::Release);
            crate::types::PTY_DATA_READY.store(true, Ordering::Release);
            crate::pty_trace::mark("p", pane_id, &bytes);
            // Wake the server loop on the event instead of leaving it to notice
            // the flag when its poll interval happens to expire.
            crate::types::wake_server_loop();
            // Answer this batch's queries in the order they were asked, with
            // one injection.  The batch is published above first, so what it
            // drew is not held behind the injection (2 to 4 ms, longer when an
            // attach fails); tmux too draws a batch and queues its replies
            // without one waiting on the other.  Anything that cannot be
            // injected goes the way it went before (`ReplyFallback`), to the
            // server loop, woken again for it here.  So does the console
            // host's own first DA1, which on a pane launch is the difference
            // between a prompt at 0.7 s and one at 3.8 s (issue #597).
            if !device_queries.is_empty() {
                if device_queries.len() >= vt100::MAX_PENDING_QUERIES {
                    crate::platform::mouse_inject::log_query_bound(pane_id, vt100::MAX_PENDING_QUERIES);
                }
                let st = decrqm_state.unwrap_or_default();
                let colours = crate::types::shared_host_colors();
                let replies = pane_replies(
                    &device_queries, &st, &colours, &mut console_host_da1_open,
                );
                if crate::clipboard_read::wanted(&replies) || crate::clipboard_read::waits(pane_id) {
                    // The server loop answers the clipboard and delivers the
                    // batch, so the replies keep their order; a batch with no
                    // clipboard query goes behind one that still waits.
                    crate::clipboard_read::queue(crate::clipboard_read::Batch::new(
                        pane_id,
                        child_pid,
                        replies,
                        color_query_pending.clone(),
                    ));
                    crate::types::wake_server_loop();
                } else if deliver_replies(pane_id, child_pid, &replies, &color_query_pending) {
                    crate::types::PTY_DATA_READY.store(true, Ordering::Release);
                    crate::types::wake_server_loop();
                }
                crate::pty_trace::mark_plain("q", pane_id);
            }
        }
    });
}

#[cfg(test)]
#[path = "../tests-rs/test_sync_output_gate.rs"]
mod test_sync_output_gate;

#[cfg(test)]
#[path = "../tests-rs/test_cold_pane_keeps_pool.rs"]
mod test_cold_pane_keeps_pool;

#[cfg(test)]
#[path = "../tests-rs/test_issue597_xtversion_reply.rs"]
mod test_issue597_xtversion_reply;

#[cfg(test)]
#[path = "../tests-rs/test_pane_reply_order.rs"]
mod test_pane_reply_order;

#[cfg(test)]
#[path = "../tests-rs/test_issue597_da_replies.rs"]
mod tests_issue597_da_replies;

#[cfg(test)]
#[path = "../tests-rs/test_issue841_winops_replies.rs"]
mod tests_issue841_winops_replies;

#[cfg(test)]
#[path = "../tests-rs/test_graphics_attribute_replies.rs"]
mod test_graphics_attribute_replies;

#[cfg(test)]
#[path = "../tests-rs/test_decrqss_replies.rs"]
mod test_decrqss_replies;

#[cfg(test)]
#[path = "../tests-rs/test_decrqm_replies.rs"]
mod test_decrqm_replies;

#[cfg(test)]
#[path = "../tests-rs/test_issue399_env_prefix.rs"]
mod test_issue399_env_prefix;

#[cfg(test)]
#[path = "../tests-rs/test_issue1077_exec_env_wrapper.rs"]
mod test_issue1077_exec_env_wrapper;

#[cfg(test)]
#[path = "../tests-rs/test_issue634_env_value_spaces.rs"]
mod test_issue634_env_value_spaces;

#[cfg(test)]
#[path = "../tests-rs/test_issue151_strict_mode.rs"]
mod test_issue151_strict_mode;

#[cfg(test)]
#[path = "../tests-rs/test_issue155_output_rendering.rs"]
mod test_issue155_output_rendering;

#[cfg(test)]
#[path = "../tests-rs/test_issue165_prediction_view_style.rs"]
mod test_issue165_prediction_view_style;

#[cfg(test)]
#[path = "../tests-rs/test_issue271_warm_pane_history.rs"]
mod test_issue271_warm_pane_history;

#[cfg(test)]
#[path = "../tests-rs/test_issue88_alt_screen_toggle.rs"]
mod test_issue88_alt_screen_toggle;

#[cfg(test)]
#[path = "../tests-rs/test_cpr_responder.rs"]
mod test_cpr_responder;

#[cfg(test)]
#[path = "../tests-rs/test_issue473_color_queries.rs"]
mod test_issue473_color_queries;

#[cfg(test)]
#[path = "../tests-rs/test_windowsapps_alias_shell.rs"]
mod test_windowsapps_alias_shell;

#[cfg(test)]
#[path = "../tests-rs/test_issue475_claude_wrapper.rs"]
mod test_issue475_claude_wrapper;

#[cfg(test)]
#[path = "../tests-rs/test_issue805_profile_wins.rs"]
mod test_issue805_profile_wins;

#[cfg(test)]
#[path = "../tests-rs/test_issue399_teammate_settings_priority.rs"]
mod test_issue399_teammate_settings_priority;

#[cfg(test)]
mod test_parser_audible_bell {
    /// Helper: create a parser, process bytes, return whether bell rang.
    fn bell_after(data: &[u8]) -> bool {
        let mut p = vt100::Parser::new(24, 80, 0);
        p.process(data);
        p.screen_mut().take_audible_bell()
    }

    /// Helper: process two chunks sequentially (simulates cross-chunk reads),
    /// return whether bell rang after the second chunk.
    fn bell_after_two_chunks(chunk1: &[u8], chunk2: &[u8]) -> bool {
        let mut p = vt100::Parser::new(24, 80, 0);
        p.process(chunk1);
        // Consume any bell from chunk1 so we only test chunk2
        let _ = p.screen_mut().take_audible_bell();
        p.process(chunk2);
        p.screen_mut().take_audible_bell()
    }

    #[test]
    fn bare_bel() {
        assert!(bell_after(b"\x07"));
    }

    #[test]
    fn bel_in_plain_text() {
        assert!(bell_after(b"hello\x07world"));
    }

    #[test]
    fn osc_title_with_bel_terminator() {
        // OSC BEL terminator is NOT an audible bell
        assert!(!bell_after(b"\x1b]0;My Title\x07"));
    }

    #[test]
    fn osc_title_with_st_terminator() {
        assert!(!bell_after(b"\x1b]0;My Title\x1b\\"));
    }

    #[test]
    fn osc_then_standalone_bel() {
        // OSC terminated by BEL, then a real standalone BEL
        assert!(bell_after(b"\x1b]0;title\x07\x07"));
    }

    #[test]
    fn multiple_osc_no_real_bel() {
        assert!(!bell_after(b"\x1b]0;title1\x07\x1b]2;title2\x07"));
    }

    #[test]
    fn empty_data() {
        assert!(!bell_after(b""));
    }

    #[test]
    fn no_bel_at_all() {
        assert!(!bell_after(b"just text\x1b[31m"));
    }

    #[test]
    fn powershell_prompt_title_no_bell() {
        // Simulates PowerShell: sets title via OSC, then prints prompt (no BEL)
        let data = b"\x1b]0;PS C:\\Users\\test\x07\x1b[32mPS>\x1b[0m ";
        assert!(!bell_after(data));
    }

    #[test]
    fn take_clears_flag() {
        let mut p = vt100::Parser::new(24, 80, 0);
        p.process(b"\x07");
        assert!(p.screen_mut().take_audible_bell());
        // Second take should be false (consumed)
        assert!(!p.screen_mut().take_audible_bell());
    }

    #[test]
    fn cross_chunk_osc_then_real_bel() {
        // Chunk 1 starts OSC without terminator; chunk 2 has the
        // OSC terminator BEL then a real standalone BEL.
        // The parser maintains state across chunks, so this works
        // correctly (unlike the old stateless scan_standalone_bel).
        let mut p = vt100::Parser::new(24, 80, 0);
        p.process(b"\x1b]0;title");
        assert!(!p.screen_mut().take_audible_bell());
        p.process(b"\x07\x07");
        assert!(p.screen_mut().take_audible_bell());
    }

    #[test]
    fn cross_chunk_osc_no_real_bel() {
        // Chunk 1 starts OSC; chunk 2 only has the OSC terminator.
        // No real bell should fire.
        assert!(!bell_after_two_chunks(b"\x1b]0;title", b"\x07"));
    }
}

// reap_children is in tree.rs

#[cfg(test)]
#[path = "../tests-rs/test_issue450_dead_warm_pane.rs"]
mod tests_issue450_dead_warm_pane;

#[cfg(test)]
#[path = "../tests-rs/test_warm_pane_start_dir.rs"]
mod tests_warm_pane_start_dir;

#[cfg(test)]
#[path = "../tests-rs/test_issue474_unix_shells.rs"]
mod tests_issue474_unix_shells;

#[cfg(test)]
#[path = "../tests-rs/test_default_shell_path_with_space_and_args.rs"]
mod tests_default_shell_path_with_space_and_args;

#[cfg(test)]
#[path = "../tests-rs/test_issue492_493_direct_spawn.rs"]
mod tests_issue492_493_direct_spawn;

#[cfg(test)]
#[path = "../tests-rs/test_issue495_cwd_hook_gate.rs"]
mod tests_issue495_cwd_hook_gate;

#[cfg(test)]
#[path = "../tests-rs/test_issue495_direct_spawn_cwd_hook.rs"]
mod tests_issue495_direct_spawn_cwd_hook;

#[cfg(test)]
#[path = "../tests-rs/test_pane_writer_queue.rs"]
mod tests_pane_writer_queue;

#[cfg(test)]
#[path = "../tests-rs/test_gitbash_resize_prime.rs"]
mod tests_gitbash_resize_prime;

#[cfg(test)]
#[path = "../tests-rs/test_psrl_history_redirect.rs"]
mod tests_psrl_history_redirect;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_pane_job.rs"]
mod tests_pane_job;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_pty_pipes_not_inheritable.rs"]
mod tests_pty_pipes_not_inheritable;

#[cfg(test)]
#[path = "../tests-rs/test_inject_paste_queue.rs"]
mod tests_inject_paste_queue;

#[cfg(test)]
#[path = "../tests-rs/test_pane_writer_transient_error.rs"]
mod tests_pane_writer_transient_error;

#[cfg(test)]
#[path = "../tests-rs/test_dashdash_window_name.rs"]
mod tests_dashdash_window_name;

#[cfg(test)]
#[path = "../tests-rs/test_issue600_bash_rehome.rs"]
mod tests_issue600_bash_rehome;

#[cfg(test)]
#[path = "../tests-rs/test_nu_rehome.rs"]
mod tests_nu_rehome;

#[cfg(test)]
#[path = "../tests-rs/test_issue672_shell_basename_classify.rs"]
mod tests_issue672_shell_basename_classify;

#[cfg(test)]
#[path = "../tests-rs/test_issue607_copy_mode_inherit.rs"]
mod tests_issue607_copy_mode_inherit;

#[cfg(test)]
#[path = "../tests-rs/test_issue630_conpty_cwd_pin.rs"]
mod tests_issue630_conpty_cwd_pin;

#[cfg(test)]
#[path = "../tests-rs/test_issue615_warm_claim_cwd_hint.rs"]
mod tests_issue615_warm_claim_cwd_hint;

#[cfg(test)]
#[path = "../tests-rs/test_issue683_shell_env.rs"]
mod tests_issue683_shell_env;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_issue712_bash_quote_strip.rs"]
mod tests_issue712_bash_quote_strip;

#[cfg(test)]
#[path = "../tests-rs/test_issue794_argv_metachars.rs"]
mod test_issue794_argv_metachars;
#[cfg(test)]
#[path = "../tests-rs/test_issue924_store_shell_session0.rs"]
mod test_issue924_store_shell_session0;
#[cfg(test)]
#[path = "../tests-rs/test_issue1115_cat_blocker_shell.rs"]
mod test_issue1115_cat_blocker_shell;
#[cfg(test)]
#[path = "../tests-rs/test_default_shell_runs_commands.rs"]
mod test_default_shell_runs_commands;
#[cfg(test)]
#[path = "../tests-rs/test_rehome_missing_dir_home.rs"]
mod test_rehome_missing_dir_home;
#[cfg(test)]
#[path = "../tests-rs/test_wslenv_psmux_session.rs"]
mod test_wslenv_psmux_session;
