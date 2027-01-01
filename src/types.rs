use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;
use std::collections::{HashMap, HashSet, VecDeque};

use crossterm::event::{KeyCode, KeyModifiers};
use portable_pty::MasterPty;
use ratatui::prelude::Rect;

use crate::terminal_features::TerminalFeatures;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Git provenance captured at compile time by `build.rs`. These let a binary
/// report the exact commit it was built from, so a build compiled from an
/// arbitrary checkout is fully identifiable. Every value falls back to
/// `"unknown"` / `"false"` when the crate is built outside a git checkout.
pub const GIT_HASH: &str = env!("PSMUX_GIT_HASH");
pub const GIT_HASH_FULL: &str = env!("PSMUX_GIT_HASH_FULL");
pub const GIT_DATE: &str = env!("PSMUX_GIT_DATE");
pub const GIT_DIRTY: &str = env!("PSMUX_GIT_DIRTY");

/// Default `escape-time` in ms.  tmux lowered it from 500 to 10 in 3.5
/// (options-table.c `.default_num = 10`, commit 2e9d7ebf: "500 is far too long
/// for modern terminals and networks").  It bounds how long the client
/// holds an ambiguous Escape (`ssh_input::escape_wait_ms`).
pub const DEFAULT_ESCAPE_TIME_MS: u64 = 10;

/// `AppState::last_window_idx` when the session has no last window (a fresh
/// session, or after the last window was killed).
pub const NO_LAST_WINDOW: usize = usize::MAX;

/// Human-readable build provenance line, e.g.
///
///   `psmux 3.3.7 (a1b2c3d 2026-07-20)`
///   `psmux 3.3.7 (a1b2c3d 2026-07-20, dirty)`   ← built from a modified tree
///   `psmux 3.3.7 (unknown commit)`               ← built without a git checkout
pub fn build_version_string() -> String {
    if GIT_HASH == "unknown" {
        return format!("psmux {VERSION} (unknown commit)");
    }
    let dirty_suffix = if GIT_DIRTY == "true" { ", dirty" } else { "" };
    if GIT_DATE == "unknown" {
        format!("psmux {VERSION} ({GIT_HASH}{dirty_suffix})")
    } else {
        format!("psmux {VERSION} ({GIT_HASH} {GIT_DATE}{dirty_suffix})")
    }
}

/// Notifications emitted to control mode clients (tmux wire-compatible).
#[derive(Clone, Debug)]
pub enum ControlNotification {
    Output { pane_id: usize, data: Vec<u8> },
    WindowAdd { window_id: usize },
    WindowClose { window_id: usize },
    WindowRenamed { window_id: usize, name: String },
    /// `%unlinked-window-add` / `-close` / `-renamed`: a window of ANOTHER
    /// session of the server (tmux control-notify.c). Only the shared server
    /// (#798, src/server/shared) sends them; a per session server has no
    /// other session.
    UnlinkedWindowAdd { window_id: usize },
    UnlinkedWindowClose { window_id: usize },
    UnlinkedWindowRenamed { window_id: usize, name: String },
    WindowPaneChanged { window_id: usize, pane_id: usize },
    LayoutChange { window_id: usize, layout: String, visible_layout: String, flags: String },
    SessionChanged { session_id: usize, name: String },
    SessionRenamed { name: String },
    SessionWindowChanged { session_id: usize, window_id: usize },
    SessionsChanged,
    PaneModeChanged { pane_id: usize },
    ClientDetached { client: String },
    Continue { pane_id: usize },
    Pause { pane_id: usize },
    /// Extended output with age information (when pause-after is active).
    ExtendedOutput { pane_id: usize, age_ms: u64, data: Vec<u8> },
    /// Pane output queued by the server loop through the client's
    /// `ControlOutputGate`; the writer decides when it reaches it whether it
    /// goes out as %output, %extended-output, a %pause, or not at all (#826).
    PaneOutput { pane_id: usize, data: Vec<u8>, seq: u64, queued_at: Instant },
    /// Subscription value changed notification.
    SubscriptionChanged {
        name: String,
        session_id: usize,
        /// (window id, window index); `None` for a session subscription,
        /// written `- -` as tmux does.
        window: Option<(usize, usize)>,
        /// `None` for a session or window subscription, written `-`.
        pane_id: Option<usize>,
        value: String,
    },
    Exit { reason: Option<String> },
    /// This control client was detached (detach-client). Written as a bare
    /// `%exit`, as tmux's client prints it for a control client
    /// (client.c:416-421), once the command in flight has written its
    /// reply; the connection then closes (#825).
    Detached,
    PasteBufferChanged { name: String },
    PasteBufferDeleted { name: String },
    ClientSessionChanged { client: String, session_id: usize, name: String },
    Message { text: String },
}

/// Per-connection control mode client state.
pub struct ControlClient {
    pub client_id: u64,
    pub cmd_counter: u64,
    pub echo_enabled: bool,
    pub notification_tx: mpsc::Sender<ControlNotification>,
    pub paused_panes: HashSet<usize>,
    /// `refresh-client -B name:what:format` subscriptions.
    /// Key = subscription name, Value = (target, format_string).
    pub subscriptions: HashMap<String, (String, String)>,
    /// Last expanded value for each subscription (for change detection).
    pub subscription_values: HashMap<String, String>,
    /// Last time each subscription was checked (rate limit: 1/s per sub).
    pub subscription_last_check: HashMap<String, Instant>,
    /// pause-after age, paused panes and the per pane backlog age, shared
    /// with the connection's writer thread (#826).
    pub output_gate: Arc<crate::control::ControlOutputGate>,
    /// Default viewport reported by `refresh-client -C`.
    pub size: Option<(u16, u16)>,
    /// Per-window viewport overrides reported as `refresh-client -C @id:WxH`.
    pub window_sizes: HashMap<usize, (u16, u16)>,
}

/// Per-client metadata stored in the server's client registry.
/// Tracks every attached PERSISTENT and CONTROL client.
#[derive(Clone, Debug)]
pub struct ClientInfo {
    pub id: u64,
    pub width: u16,
    pub height: u16,
    pub connected_at: std::time::Instant,
    pub last_activity: std::time::Instant,
    /// Synthetic TTY name for display (e.g. "/dev/pts/1")
    pub tty_name: String,
    /// True for CONTROL/CONTROL_NOECHO clients
    pub is_control: bool,
    /// Terminal capabilities reported at attach, including unknown bits.
    pub termfeatures: TerminalFeatures,
    /// TERM in the client's environment at attach, empty when it has none,
    /// which `terminal-features` patterns match against (tty-term.c:627).
    pub term: String,
    /// The session THIS client was in before it switched here, if any.
    ///
    /// psmux runs one server per session, so a switch tears the client off one
    /// server and re-attaches it to another; only the client process spans both
    /// and knows the pair. It reports the session it left on the attach
    /// handshake and it is recorded here. Before this existed, `switch-client
    /// -l` consulted a single data-dir-global `last_session` file that every
    /// attach overwrote, so the only value that could survive its
    /// "not the current session" filter was one written by a DIFFERENT client,
    /// and `-l` relocated this client into a session it had never visited
    /// (issue #566). `None` means this client has not switched yet, which is
    /// the honest answer rather than somebody else's history.
    pub last_session: Option<String>,
    /// Process id of the attached client (`#{client_pid}`), 0 until known.
    ///
    /// The server reads it from the owner of the client's end of the loopback
    /// connection, so it is the real attaching process for a TUI client, a
    /// read only one and a control mode one alike (issue #724).
    pub pid: u32,
    /// `attach -r` (tmux CLIENT_READONLY): the client may look but not type.
    pub readonly: bool,
    /// The client's terminal has focus (tmux CLIENT_FOCUSED), from its own
    /// focus-in / focus-out reports.
    pub focused: bool,
}

/// A `command-prompt` the server asks one attached client to open (#789 follow
/// up). The command line that ran `psmux command-prompt` has no prompt of its
/// own, so, as in tmux (status_prompt_set on the target client), the prompt
/// opens on an attached client and runs there exactly as a prefix binding's
/// does. It travels in the state frame as `prompt_request`.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PromptRequest {
    pub id: u64,
    /// The target client's process id. 0 when the server does not know it,
    /// and then any attached client takes the request.
    pub pid: u32,
    /// The target client's connection id; the server's own bookkeeping.
    #[serde(skip)]
    pub client_id: u64,
    /// One `(label, initial text)` per prompt, formats already expanded.
    pub prompts: Vec<(Option<String>, String)>,
    pub template: Option<String>,
    pub key: bool,
    pub single: bool,
    pub numeric: bool,
    pub search: bool,
    /// A prompt of tmux's `command` type, where Tab completes a word
    /// (CommandPromptSpec::completes). A server from before this field
    /// sends none, and its prompts do not complete.
    #[serde(default)]
    pub complete: bool,
}

/// The synthetic tty a client is listed under (`#{client_name}`): its process
/// id when known, else its connection id (issue #724).
pub fn client_tty_name(cid: u64, pid: Option<u32>) -> String {
    match pid {
        Some(p) if p != 0 => format!("/dev/pts/{}", p),
        _ => format!("/dev/pts/{}", cid),
    }
}

/// The `remain-on-exit` window and pane option, tmux's CHOICE of `off`,
/// `on`, `failed`, `key` and `failed-key` (options-table.c:93-95 at tmux 3.8,
/// numbers 0 to 4; `failed-key` is new in 3.8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RemainOnExit {
    /// The pane closes when its program exits.
    #[default]
    Off,
    /// The pane stays, dead, until it is respawned or killed.
    On,
    /// The pane stays only when its program exited with a nonzero status.
    Failed,
    /// The pane stays until a key typed in a client reaches it
    /// (server-client.c:1411-1428).
    Key,
    /// `failed` and `key` together: a clean exit closes the pane, a failed
    /// one keeps it until a key is typed in it.
    FailedKey,
}

impl RemainOnExit {
    /// One of tmux's five names; anything else is no value
    /// (options_find_choice, `unknown value: X`).
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "on" => Some(Self::On),
            "failed" => Some(Self::Failed),
            "key" => Some(Self::Key),
            "failed-key" => Some(Self::FailedKey),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Failed => "failed",
            Self::Key => "key",
            Self::FailedKey => "failed-key",
        }
    }

    /// Whether a pane whose program just exited stays (server-fn.c:385-394):
    /// `failed` and `failed-key` keep it only for a nonzero status.
    pub fn keeps(self, exit_success: bool) -> bool {
        match self {
            Self::Off => false,
            Self::On | Self::Key => true,
            Self::Failed | Self::FailedKey => !exit_success,
        }
    }

    /// Whether a key typed in the dead pane closes it: `key` and
    /// `failed-key` (server-client.c:1423).
    pub fn closes_on_key(self) -> bool {
        matches!(self, Self::Key | Self::FailedKey)
    }

    /// `set remain-on-exit` with no value (options.c:1263-1266): `off` and
    /// `on` swap, `failed`, `key` and `failed-key` stay as they are.
    pub fn toggled(self) -> Self {
        match self {
            Self::Off => Self::On,
            Self::On => Self::Off,
            other => other,
        }
    }
}

/// How the program in a pane that remain-on-exit kept ended, for
/// `#{pane_dead_status}` and `#{pane_dead_time}` (format.c:2269-2312).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeadInfo {
    /// The exit code. Windows has no signals, so `#{pane_dead_signal}` stays
    /// empty and the code is always the status.
    pub status: u32,
    /// When the pane died, the time tmux keeps in `wp->dead_time`.
    pub time: jiff::Timestamp,
}

/// Which client a format is expanded for (`display-message -c`, issue #724).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientSel {
    /// A server-side client id (a control mode client asking about itself).
    Id(u64),
    /// A client name or tty as the user typed it (`/dev/pts/3`, `pts/3`).
    Name(String),
}

/// A pane's standing authorization to receive wheel reports (issue #613).
///
/// tmux keeps this on `struct screen` as `s->mode & ALL_MOUSE_MODES`: it is set
/// by the application's own DECSET (input.c:2053), cleared by its DECRST
/// (input.c:1959) or by `screen_reinit` when the pane respawns (screen.c:115),
/// and there is no third party who could revoke it because there is no console.
///
/// psmux has a console in the way, so it records WHO earned the authorization
/// and keeps it for as long as that process is alive inside the pane.  A child
/// rewriting the console mode word cannot revoke what it never granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WheelAuth {
    /// The pane's foreground leaf pid at the moment a mouse signal was first
    /// observed.  Liveness of THIS pid is what keeps the latch.
    pub owner_pid: u32,
    /// `(checked_at, still_alive)`, same 2 second TTL as the other
    /// mouse-inject detectors, so a wheel burst costs one process walk.
    pub alive_cache: Option<(Instant, bool)>,
}

pub struct Pane {
    pub master: Box<dyn MasterPty>,
    pub writer: Box<dyn crate::pane::PaneInputSink>,
    pub child: Box<dyn portable_pty::Child>,
    pub term: Arc<Mutex<vt100::Parser>>,
    /// While copy mode displays this pane, `term` holds a frozen *snapshot* of
    /// the screen and this holds the live parser, which the PTY reader keeps
    /// feeding through its own `Arc` (see `Pane::enter_copy_snapshot`).
    ///
    /// Copy mode on a snapshot is what tmux does (`window_copy_init` copies the
    /// pane's grid).  Without it the frozen view sits on the live grid, so rows
    /// entering scrollback churn underneath the offset the user is anchored to;
    /// once those rows are evicted the view is stranded on the oldest retained
    /// line — psmux reproduced as `#{scroll_position} == #{history_size}` while
    /// pi redrew, stuck until Esc.
    pub live_term: Option<Arc<Mutex<vt100::Parser>>>,
    pub last_rows: u16,
    pub last_cols: u16,
    pub id: usize,
    pub title: String,
    /// When true, `infer_title_from_prompt` will not overwrite the title.
    /// Set by `select-pane -T` (explicit title). Cleared by `select-pane -T ""`.
    pub title_locked: bool,
    /// Cached child process PID for Windows console mouse injection.
    /// Lazily extracted on first mouse event.
    pub child_pid: Option<u32>,
    /// Monotonic counter incremented by the PTY reader thread each time new
    /// output is processed.  Checked by the server to know when the screen
    /// has actually changed (avoids serialising stale frames).
    pub data_version: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Timestamp of the last auto-rename foreground-process check (throttled to ~1/s).
    pub last_title_check: Instant,
    /// Timestamp of the last infer_title_from_prompt call in layout serialisation (throttled to ~2/s).
    pub last_infer_title: Instant,
    /// True when the child process has exited but remain-on-exit keeps the pane visible.
    pub dead: bool,
    /// The exit status and time of death of a dead pane, `None` while it runs.
    pub dead_info: Option<DeadInfo>,
    /// Timestamp of the last printable keystroke routed via the INTERACTIVE
    /// text-input route (`handle_key -> forward_key_to_active`); `None` until
    /// the first one. NOT updated by the injected route (`send-keys` /
    /// `send-paste` / `send-text`). Exposed read-only as the
    /// `#{pane_last_text_input}` format variable. Lives on the pane, so it's
    /// freed with it (no separate lifecycle / file).
    pub last_text_input: Option<Instant>,
    /// The last NON-text key routed via the INTERACTIVE input route
    /// (`handle_key -> forward_key_to_active`): its canonical bind-key name
    /// (`Escape`, `Enter`, `Up`, `F9`, `C-c`, `M-a`, ...) + the `Instant` it
    /// arrived; `None` until the first one. Same route contract as
    /// `last_text_input` (NOT updated by the injected route). The text vs
    /// non-text split is `is_text_input_key`. Exposed read-only as
    /// `#{pane_last_special_key}` / `#{pane_last_special_key_ms}`.
    pub last_special_key: Option<(Instant, String)>,
    /// Cached VT bridge detection result (for mouse injection).
    /// Updated on first mouse event and refreshed every 2 seconds.
    pub vt_bridge_cache: Option<(Instant, bool)>,
    /// Cached ENABLE_VIRTUAL_TERMINAL_INPUT query result (for mouse injection).
    /// When true, the child's console input has VTI set, meaning VT mouse
    /// sequences can be delivered.  Refreshed every 2 seconds.
    pub vti_mode_cache: Option<(Instant, bool)>,
    /// Cached console INPUT MODE WORD of the pane's child (for the mouse
    /// injection heuristics).  `None` inside the tuple means the probe itself
    /// failed; the whole field being `None` means it has not run yet.
    /// Refreshed every 2 seconds.
    ///
    /// The whole word is cached rather than one bit because the two questions
    /// asked of it need different parts of it: `ENABLE_MOUSE_INPUT` alone says
    /// the console can deliver MOUSE_EVENT records (it is set in the inherited
    /// Windows default, so it does NOT mean the child asked), while the raw
    /// mode shape says the child deliberately configured itself to read them.
    pub mouse_input_cache: Option<(Instant, Option<u32>)>,
    /// True once psmux has written a WIN32 INPUT MODE key sequence
    /// (`ESC [ Vk ; Sc ; Uc ; Kd ; Cs ; Rc _`) into this pane's ConPTY input
    /// pipe — today only `send-keys C-<letter>`, which needs that form so the
    /// child sees a real `VK + LEFT_CTRL_PRESSED` record (issue #305).
    ///
    /// It has to be remembered because writing one is a ONE-WAY latch on the
    /// other side: conhost's input state machine concludes the terminal speaks
    /// win32 input mode and, from then on, stops dispatching a DANGLING `ESC`
    /// at the end of a write as the Escape key — it holds it as the possible
    /// start of a longer sequence instead.  A bare `0x1b` therefore never
    /// reaches the pane application again (issue #588: one `send-keys ... C-m`
    /// and Escape stopped working in bash, in nvim, in WSL).  Measured under a
    /// bare pseudoconsole: `1b` alone arrives as `key=Escape` before the win32
    /// sequence and is swallowed after it, while the same key written AS a
    /// win32 sequence arrives correctly either way.
    ///
    /// So once this is set, `input::write_pane_input` encodes a lone Escape in
    /// win32 form too, which is the only thing conhost still accepts.  It
    /// belongs to the pane because the latch belongs to that one ConPTY: a new
    /// window is unaffected, and `respawn_active_pane` clears it with the rest
    /// of the per-ConPTY caches.
    pub win32_input_latched: bool,
    /// `select-pane -d` / `-e`: tmux's per-pane `PANE_INPUTOFF` flag
    /// (cmd-select-pane.c sets and clears it, tmux.h `PANE_INPUTOFF`).
    ///
    /// While it is set, nothing typed or sent as INPUT reaches the pane's
    /// program: tmux's `window_pane_key` (window.c) returns before
    /// `input_key_pane` for such a pane, so keys from an attached client,
    /// every `send-keys` form, `send-prefix` and forwarded mouse events are
    /// dropped, `window_pane_copy_key` leaves the pane out of a
    /// `synchronize-panes` fan out, and `paste-buffer` writes nothing
    /// (cmd-paste-buffer.c checks the flag before `bufferevent_write`).
    ///
    /// Two things deliberately still get through, because tmux does not route
    /// them through `window_pane_key`'s program half: keys a pane MODE consumes
    /// (copy mode and its prompts, `send-keys -X`), and the server's own replies
    /// to the program's terminal queries (CPR, DA, OSC 4/10/11 colours, focus
    /// reports).  The replies share `writer` with input, which is why the gate
    /// lives at the input entry points (`input::input_target_accepts_input`
    /// and its callers) and never in the writer.
    ///
    /// Like tmux's `wp->flags`, it belongs to the pane, not to its process:
    /// `respawn-pane` keeps it (spawn.c only clears PANE_STATUSREADY and
    /// PANE_STATUSDRAWN on a respawn), and swap/break/join-pane move it with
    /// the pane.  Exposed read-only as `#{pane_input_off}`.
    pub input_off: bool,
    /// Cached foreground-process classification for the scroll-wheel
    /// alternate-scroll decision (issue #277): `(timestamp, is_shell,
    /// foreground_exe_name)`. `is_shell` mirrors
    /// `platform::process_info::foreground_is_shell`'s tri-state contract
    /// (only a confirmed non-shell foreground enables alternate-scroll);
    /// `foreground_exe_name` is used to special-case legacy DOS-heritage
    /// pagers (`more.com`) that don't consume arrow keys. Refreshed every
    /// 2 seconds, same TTL as the other mouse-inject detectors above.
    pub scroll_fg_cache: Option<(Instant, bool, Option<String>)>,
    /// Wheel-forward attribution for the pane's mouse protocol (#548
    /// follow-up): `(mode, app_owned)` for the currently active DECSET
    /// 1000/1002/1003 tracking, `None` while no protocol is on.
    /// `app_owned` is sampled ONCE per protocol transition, at enablement
    /// time, from `foreground_is_shell`: PSReadLine enables tracking
    /// spuriously while the shell owns the prompt (`app_owned = false`,
    /// wheel enters copy mode like tmux over a plain pane), while a real
    /// main-screen mouse consumer (Copilot CLI, the #570 echo child)
    /// enables it after taking the foreground (`app_owned = true`, wheel
    /// is forwarded — tmux `mouse_any_flag` parity).  Updated by
    /// `window_ops::update_mouse_proto_owner` on the server data tick.
    pub mouse_proto_owner: Option<(vt100::MouseProtocolMode, bool)>,
    /// Pane-owned wheel authorization latch (issue #613).
    ///
    /// Both #598 signals — `mouse_proto_owner` and the live
    /// `ENABLE_MOUSE_INPUT` probe — resolve to the same console input mode
    /// word, and that word belongs to the CONSOLE, not to the application.
    /// Any descendant that enters raw mode assigns it wholesale (libuv writes
    /// `ENABLE_WINDOW_INPUT | ENABLE_VIRTUAL_TERMINAL_INPUT` and restores
    /// nothing), conhost reports the loss upstream as `ESC[?1003;1006l`, and
    /// the pane's wheel goes silent for good even though its application never
    /// changed its mind.
    ///
    /// This latch is psmux's stand-in for tmux's `s->mode & ALL_MOUSE_MODES`,
    /// which lives on the pane's own screen and no other process can reach.
    /// It is earned by a confirmed non-shell foreground, anchored to that
    /// process's pid, and dropped when it exits.  See
    /// `window_ops::latch_wheel_auth`.
    pub wheel_auth: Option<WheelAuth>,
    /// Last cursor shape requested by the child process via DECSCUSR (`\x1b[N q`).
    /// 0 = no override (use PSMUX_CURSOR_STYLE default), 1-6 = DECSCUSR values.
    pub cursor_shape: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// Set by the PTY reader thread when a BEL character (\x07) is detected.
    /// Consumed by the server loop to set the window's bell_flag.
    pub bell_pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set by the PTY reader thread when ESC[6n (Cursor Position Request) is
    /// detected in the child's output.  Consumed by the server loop, which
    /// then injects ESC[row;colR into the pane's PTY input.  This handles
    /// the case where pwsh re-issues the CPR after lock/unlock — the single
    /// preemptive write at spawn time is no longer in the pipe at that point.
    pub cpr_pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Issue #473: bitmask of terminal color queries detected by the PTY
    /// reader thread in the child's output.  Bits 0-15 = OSC 4;<i>;? palette
    /// queries, bit 16 = OSC 10;? (foreground), bit 17 = OSC 11;? (background),
    /// bit 18 = CSI ?996n (light/dark scheme).  Consumed by the server loop,
    /// which injects the corresponding color responses so pane applications
    /// (GitHub Copilot CLI, vim, etc.) can detect the terminal palette.
    pub color_query_pending: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// Per-pane copy mode state (tmux-style pane-local copy mode).
    /// Some(_) when this pane is in copy mode, None otherwise.
    pub copy_state: Option<CopyModeState>,
    /// Per-pane style string (set via `select-pane -P "bg=...,fg=..."`).
    /// Matches tmux's `window-style` / `window-active-style` pane option.
    /// Stored for API compatibility; ConPTY rendering doesn't support
    /// per-pane fg/bg tinting so this is not rendered yet.
    pub pane_style: Option<String>,
    /// Pane-scoped options set via `set-option -p` (issue #580, the Claude
    /// Code teammate backend's scope).  Currently wired: `remain-on-exit`
    /// (`on`/`off`/`failed`, consulted by `prune_exited` and overriding the
    /// session-global).  Unwired pane options are rejected loudly at set
    /// time rather than stored as silent no-ops.
    pub pane_options: std::collections::HashMap<String, String>,
    /// When set, the layout serialiser renders this pane as blank until
    /// the deadline passes.  Used to hide injected cd+cls commands during
    /// warm session claiming so the user never sees a flash.
    pub squelch_until: Option<Instant>,
    /// Per-pane output ring buffer for control mode %output notifications.
    /// Filled by the PTY reader thread, drained by the server loop.
    pub output_ring: Arc<Mutex<VecDeque<u8>>>,
    /// When the pane's shell was spawned (monotonic), and only for panes that
    /// carry a real, restartable default shell. `None` for popup, proxy, and
    /// empty (`-E`) panes, which must never be auto-respawned. Used by the
    /// opt-in `@heal-crashed-panes` self-heal: a shell that exits within a
    /// short grace window of spawn is treated as a crash-on-startup (e.g. the
    /// #450 pwsh `ReadLineFromFile` FailFast right after a warm-pane transplant)
    /// and respawned in place, so the user still gets a working window.
    pub spawned_at: Option<Instant>,
    /// The command operand this pane was created with, exposed read-only as
    /// `#{pane_start_command}` (issue #580). tmux keeps the spawn argv on the
    /// pane (`window_pane.argc/argv`, set in `spawn.c` only when a command was
    /// actually given) and `format_cb_start_command` stringifies it, which
    /// yields the EMPTY STRING for a pane running the plain default shell.
    /// psmux carries the operand as one string, so the same contract is: empty
    /// for a default-shell pane (including a transplanted warm-pool spare),
    /// the user's command otherwise. Set at every spawn site
    /// (`new-session`/`new-window`/`split-window`, string and `--` argv form)
    /// and replaced by `respawn-pane`/`respawn-window` ONLY when that respawn
    /// carried a command of its own (tmux spawn.c: "Replace the stored
    /// arguments if there are new ones").
    pub start_command: String,
    /// The directory this pane was ASKED to start in, kept until the shell is
    /// observed to actually be somewhere (issue #615 follow up).
    ///
    /// tmux stores the requested cwd on the pane (`window_pane.cwd`, spawn.c)
    /// and the child is `chdir`ed into it before `exec`, so `#{pane_current_path}`
    /// is right from the instant the pane exists.  psmux cannot do that for a
    /// pane claimed from the warm pool: that shell is ALREADY RUNNING in the
    /// directory the pool spawned it in (the server's own cwd), and a running
    /// process's cwd cannot be set from outside, so `-c <dir>` is honoured by
    /// typing a `cd` into it (`pane::silent_rehome`).  That line runs instantly
    /// on an idle box and seconds later when the machine is loaded and the
    /// spare is still booting.  Until it does, the PEB reading is the POOL's
    /// directory, and `#{pane_current_path}` used to report it.
    /// That is how `split-window -c <dir>` could answer with the server's own
    /// working directory, which is never a directory the user asked for.
    ///
    /// With the hint set, the requested directory is reported for exactly as
    /// long as the pane's process is still sitting in the pre-`cd` directory.
    /// The moment the reading moves, whether to the requested directory or
    /// anywhere else because the user typed their own `cd` first, the live
    /// reading takes over permanently.
    pub cwd_hint: Option<CwdHint>,
}

impl Pane {
    /// May input reach this pane's program?  False after `select-pane -d`
    /// (see [`Pane::input_off`]); every key, paste and mouse forward to the
    /// program checks this.
    pub fn accepts_input(&self) -> bool {
        !self.input_off
    }

    /// Display this pane through a copy-mode snapshot: `term` becomes a frozen
    /// copy of the current screen and the live parser is parked in
    /// `live_term`.  The PTY reader keeps feeding the live parser, so the
    /// application keeps running while the user reads.
    ///
    /// Idempotent: a second call while a snapshot is installed does nothing.
    pub fn enter_copy_snapshot(&mut self) {
        if self.live_term.is_some() {
            return;
        }
        let snapshot = match self.term.lock() {
            Ok(term) => {
                let mut snapshot = term.snapshot();
                // A snapshot takes no output. Only a resize adds to its
                // history, and that must not drop lines the user is reading.
                // (The alternate screen keeps no history.)
                if !snapshot.screen().alternate_screen() {
                    snapshot.screen_mut().set_scrollback_len(usize::MAX);
                }
                snapshot
            }
            // Poisoned mutex (reader thread panicked): stay on the live screen
            // rather than dropping the pane's terminal.
            Err(_) => return,
        };
        let live = Arc::clone(&self.term);
        self.term = Arc::new(Mutex::new(snapshot));
        self.live_term = Some(live);
    }

    /// Drop the snapshot and show the live screen again, with everything the
    /// application printed while copy mode was up.  Idempotent.
    pub fn leave_copy_snapshot(&mut self) {
        if let Some(live) = self.live_term.take() {
            self.term = live;
        }
    }

    /// The parser holding the pane's **live** screen.
    ///
    /// While copy mode is up `term` is the frozen snapshot the user is
    /// reading, and this is the parser the PTY reader keeps feeding.
    /// Commands that inspect the pane itself rather than the copy-mode
    /// view -- `capture-pane` and its `-e`/`-S`/`-E` variants, matching
    /// tmux, whose capture reads `wp->base` and never the copy-mode
    /// grid -- must go through here.  Outside copy mode it is `term`.
    pub fn live_parser(&self) -> &Arc<Mutex<vt100::Parser>> {
        self.live_term.as_ref().unwrap_or(&self.term)
    }

    /// The pane's OSC 9;4 state and value, hidden and 0 until it sets one, as
    /// tmux's `screen_reinit` starts them (screen.c:139 at tag 3.8).
    pub fn progress(&self) -> (u8, u8) {
        self.live_parser()
            .lock()
            .ok()
            .and_then(|parser| parser.screen().progress())
            .unwrap_or((0, 0))
    }

    /// The view parser plus, while a copy-mode snapshot is installed, the live
    /// parser behind it.
    ///
    /// Anything that reconfigures the terminal (resize, `history-limit`,
    /// `alternate-screen`) must reach both, or the live screen comes back with
    /// a stale geometry the moment copy mode exits.
    pub fn each_term(&self) -> impl Iterator<Item = &Arc<Mutex<vt100::Parser>>> {
        std::iter::once(&self.term).chain(self.live_term.iter())
    }

    /// Mutable counterpart of [`Pane::each_term`].
    pub fn for_each_term_mut<F: FnMut(&mut Arc<Mutex<vt100::Parser>>)>(&mut self, mut f: F) {
        f(&mut self.term);
        if let Some(live) = self.live_term.as_mut() {
            f(live);
        }
    }
}

/// A pane's requested-but-not-yet-observed working directory. See
/// [`Pane::cwd_hint`].
#[derive(Debug)]
pub struct CwdHint {
    /// The pane process the hint describes.  A `respawn-pane` (or any other
    /// path that puts a different child behind the pane) changes `child_pid`,
    /// which retires the hint without every respawn site having to know it
    /// exists.
    pub pid: Option<u32>,
    /// The directory the pane was asked for, in native form.
    pub requested: String,
    /// The reading taken the moment before the `cd` was injected: the
    /// directory the process is in until the shell moves itself. `None` when
    /// nothing could be read, in which case any successful reading is trusted.
    pub stale: Option<String>,
    /// Latched once a reading other than `stale` is seen, so a later `cd` back
    /// into `stale` cannot resurrect the hint.
    pub settled: std::sync::atomic::AtomicBool,
    /// The injected `cd` moves the WIN32 working directory too, so once its
    /// trailing clear has reached the parser the PEB reading is the truth.
    /// True for PowerShell (the rehome line calls `SetCurrentDirectory`) and
    /// cmd.exe.  False for POSIX shells: Git Bash's `cd` moves only its own
    /// cwd, the PEB keeps the pool's directory forever, and the request is the
    /// only right answer (test_issue672).
    pub reading_follows_cd: bool,
}

/// Pre-spawned shell ready to be transplanted into a new window instantly.
/// The shell has already loaded its profile (~470ms for pwsh), so the prompt
/// appears immediately when the user creates a new window — matching wezterm's
/// perceived "instant tab" experience.
pub struct WarmPane {
    pub master: Box<dyn MasterPty>,
    pub writer: Box<dyn crate::pane::PaneInputSink>,
    pub child: Box<dyn portable_pty::Child>,
    pub term: Arc<Mutex<vt100::Parser>>,
    pub data_version: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub cursor_shape: std::sync::Arc<std::sync::atomic::AtomicU8>,
    pub bell_pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub cpr_pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Issue #473: color query bitmask (see `Pane::color_query_pending`).
    pub color_query_pending: std::sync::Arc<std::sync::atomic::AtomicU32>,
    pub child_pid: Option<u32>,
    pub pane_id: usize,
    pub rows: u16,
    pub cols: u16,
    pub output_ring: Arc<Mutex<VecDeque<u8>>>,
    /// When this spare's shell was created. The pool hands out the OLDEST
    /// spare first, because a spare's usefulness is entirely a function of how
    /// much of its shell startup has already elapsed: transplanting a spare
    /// that was spawned 5ms ago costs the caller the whole shell boot, exactly
    /// as a cold spawn would.
    pub spawned_at: std::time::Instant,
    /// Has this spare's shell finished starting? A spare becomes a pool member
    /// about 25ms after it is asked for (that is just `CreateProcess` plus a
    /// ConPTY) but is not worth transplanting for another ~400ms, which is how
    /// long pwsh takes to put a prompt on the screen. Handing out a spare in
    /// between is indistinguishable from a cold spawn: the window opens and
    /// sits blank for the rest of the shell's startup.
    ///
    /// Maintained by [`WarmPane::refresh_ready`]; only ready spares are ever
    /// handed to a caller.
    pub ready: bool,
    /// Readiness bookkeeping: the last `data_version` seen and when it last
    /// changed, which is how "the shell stopped writing" is detected.
    pub last_dv: u64,
    pub last_change: std::time::Instant,
    /// Trace bookkeeping (`PSMUX_WARM_TRACE=1`): whether the "spare became
    /// ready" line has already been emitted for this spare.
    pub trace_settled: bool,
    /// Whether [WarmPane::ready] was set by the [WARM_READY_MAX_WAIT]
    /// backstop rather than by the shell going quiet. Trace and diagnostics.
    pub ready_via_backstop: bool,
    /// Whether this spare's screen has shown any visible character yet (a
    /// prompt, a banner). Rechecked only when its output changes.
    pub shows_text: bool,
    /// How long after spawn the screen first showed text: the shell's real
    /// boot time, profile included. Kept watching after the
    /// [`WARM_READY_MAX_WAIT`] backstop has called the spare ready, because a
    /// shell that needs longer than the backstop is exactly the case the pool
    /// has to learn about (#605, see [`WarmPool::slow_shell`]).
    pub text_after: Option<std::time::Duration>,
    /// Whether this spare's boot time says anything about the shell: true
    /// for a spare spawned outside a surge. A surge boots up to eight shells
    /// at once at normal class, and on a 4 CPU VM those took 4 s even with no
    /// profile at all, which would read as a slow shell and turn off the very
    /// surge that made them slow.
    pub measures_boot: bool,
    /// Whether this spare's working set has been handed back
    /// (`spare_boot::trim_now`): once, after it has sat at its prompt for
    /// `spare_boot::trim_after`.
    pub trimmed: bool,
    /// The directory this spare's shell was STARTED in: the `cwd` handed to
    /// `CreateProcessW`, read back off the command it was built with.
    ///
    /// A creation asking for that same directory gets a shell that is already
    /// exactly what a cold spawn there would produce, so it is transplanted as
    /// is. Re-homing it anyway types `cd <dir>; cls` into the shell, blanks the
    /// pane, and leaves the window empty until the shell has run that line and
    /// drawn a fresh prompt, which is a whole shell round trip on the critical
    /// path of every warm creation, and costs 100 to 300 ms whenever the
    /// machine is busy (for example while the claim's own refills boot).
    pub spawn_cwd: Option<std::ffi::OsString>,
    /// The host terminal palette this spare's shell was spawned with, planted
    /// on it as `PSMUX_HOST_COLORS` (`pane::set_host_colors_env`).
    ///
    /// A child's environment block cannot be changed from outside once it is
    /// running, so this is not bookkeeping — it is the palette this spare will
    /// hand to whatever process it is transplanted into, for the rest of that
    /// pane's life. The server usually learns its real palette only when a
    /// client attaches and reports it, which is after the pool has been
    /// filled, so a spare can easily be holding a palette the server no longer
    /// believes. Recorded here so such a spare can be retired instead of
    /// transplanted (see `warm_pane_sync::for_host_colors_change`).
    pub host_colors: Option<HostColors>,
}

/// How long a spare's output has to stay unchanged before its shell counts as
/// started.
///
/// Measured, not guessed: a pwsh spare writes its prompt and goes quiet about
/// 155ms after spawn, and a claim of a spare 374ms old was instant while claims
/// at 30ms and 40ms both cost ~380ms more. 250ms of quiet puts readiness at
/// ~405ms after spawn, which is exactly where the instant claims begin.
pub const WARM_READY_QUIET: std::time::Duration = std::time::Duration::from_millis(250);

/// Backstop: a spare this old counts as ready however little it has written.
///
/// Readiness is inferred from output, so a `default-shell` that prints nothing
/// at all (or never stops printing) would otherwise never be handed out and
/// every creation would cold spawn forever. Past this age the pool behaves as
/// it did before readiness existed, which is the old, merely imperfect,
/// behaviour rather than a new failure.
pub const WARM_READY_MAX_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

/// Holds a fresh server's background shell spawns (the spare pool refill and
/// the warm standby server) while a shell somebody is waiting on is booting.
///
/// Measured: a pwsh 7 that boots while other pwsh 7 processes boot beside it
/// waits, it does not compute. With no psmux involved at all, one pwsh launched
/// together with K others reached its first line of script later than alone by
/// ~70 ms (K=1), ~110 ms (K=2) and ~200 ms (K=4), at the same CPU time, while
/// four Windows PowerShell 5.1 neighbours cost it only ~30 ms. A neighbour that
/// starts later costs less: two started 150, 300 and 450 ms after the measured
/// shell cost it ~90, ~50 and ~0 ms. A cold `new-session` used to start four
/// such neighbours while the user's own shell was booting, which was the whole
/// of the old bimodal launch.
///
/// The hold watches every pane that exists while it is on, not only the first:
/// a window or split created during the hold finds the pool empty and cold
/// spawns, and releasing the pool beside that spawn would hand the contention
/// the launch lost straight to the first window. A shell counts as started
/// when its screen shows visible text (a pwsh prompt, or whatever its profile
/// prints first; ConPTY's own startup sequences draw nothing), or when it has
/// written and then been quiet for [`WARM_READY_QUIET`] (a shell that draws
/// nothing visible). [`WARM_READY_MAX_WAIT`] after the last pane joined, the
/// hold lets go regardless.
pub struct BootHold {
    shells: Vec<HeldShell>,
    armed: std::time::Instant,
    /// The standby server spawn that was due at startup and is owed on release.
    pub standby_owed: bool,
}

struct HeldShell {
    pane_id: usize,
    data_version: std::sync::Arc<std::sync::atomic::AtomicU64>,
    term: std::sync::Arc<std::sync::Mutex<vt100::Parser>>,
    last_dv: u64,
    last_change: std::time::Instant,
    started: bool,
}

/// Whether a pane's screen shows any visible character.
pub(crate) fn screen_has_text(term: &std::sync::Mutex<vt100::Parser>) -> bool {
    match term.lock() {
        Ok(p) => p.screen().contents().chars().any(|c| !c.is_whitespace()),
        Err(_) => true,
    }
}

impl BootHold {
    pub fn new(now: std::time::Instant) -> Self {
        Self { shells: Vec::new(), armed: now, standby_owed: false }
    }
    /// Start watching a pane. A pane already watched is ignored; a new one
    /// restarts the backstop, since somebody is now waiting on it.
    pub fn watch(
        &mut self,
        pane_id: usize,
        data_version: std::sync::Arc<std::sync::atomic::AtomicU64>,
        term: std::sync::Arc<std::sync::Mutex<vt100::Parser>>,
        now: std::time::Instant,
    ) -> bool {
        if self.shells.iter().any(|s| s.pane_id == pane_id) {
            return false;
        }
        let last_dv = data_version.load(std::sync::atomic::Ordering::Relaxed);
        let started = last_dv > 0 && screen_has_text(&term);
        self.shells.push(HeldShell { pane_id, data_version, term, last_dv, last_change: now, started });
        self.armed = now;
        true
    }
    pub fn watching(&self, pane_id: usize) -> bool {
        self.shells.iter().any(|s| s.pane_id == pane_id)
    }
    /// Whether every watched shell has started (or the backstop has expired).
    pub fn released(&mut self, now: std::time::Instant) -> bool {
        let mut all = true;
        for s in self.shells.iter_mut().filter(|s| !s.started) {
            let dv = s.data_version.load(std::sync::atomic::Ordering::Relaxed);
            if dv != s.last_dv {
                s.last_dv = dv;
                s.last_change = now;
                if screen_has_text(&s.term) {
                    s.started = true;
                }
                if crate::startup_trace::on() {
                    crate::startup_trace::mark_detail(
                        "srv.boot.output",
                        &format!("pane={} dv={} started={}", s.pane_id, dv, s.started),
                    );
                }
            }
            if !s.started && dv > 0 && now.saturating_duration_since(s.last_change) >= WARM_READY_QUIET {
                s.started = true;
            }
            all &= s.started;
        }
        all || now.saturating_duration_since(self.armed) >= WARM_READY_MAX_WAIT
    }
}

impl WarmPane {
    /// One token describing this spare for the warm trace:
    /// `id:age ms:state:data_version:quiet ms`, state being `Q` (ready because
    /// its output went quiet), `B` (ready only by the backstop) or `W` (still
    /// warming).
    pub fn trace_token(&self, now: std::time::Instant) -> String {
        let st = if !self.ready { "W" } else if self.ready_via_backstop { "B" } else { "Q" };
        format!(
            "{}:{:.0}:{}:{}:{:.0}",
            self.pane_id,
            now.saturating_duration_since(self.spawned_at).as_secs_f64() * 1000.0,
            st,
            self.data_version.load(std::sync::atomic::Ordering::Relaxed),
            now.saturating_duration_since(self.last_change).as_secs_f64() * 1000.0
        )
    }
    /// Trace only: the last non blank line on this spare's screen.
    pub fn trace_last_line(&self) -> String {
        match self.term.lock() {
            Ok(p) => p
                .screen()
                .contents()
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .chars()
                .take(60)
                .collect(),
            Err(_) => String::from("<poisoned>"),
        }
    }
    /// Recompute [`WarmPane::ready`]. Cheap enough for every loop tick: one
    /// relaxed atomic load per spare, and it returns immediately once ready.
    pub fn refresh_ready(&mut self, now: std::time::Instant) -> bool {
        if self.ready {
            return true;
        }
        let dv = self.watch_output(now);
        // #661: a spare is ready once its screen shows something, which for
        // pwsh is the prompt itself, drawn in one batch with nothing after it.
        // Readiness used to be WARM_READY_QUIET of silence, and a pwsh that is
        // still loading writes ConPTY's own setup sequences (nothing visible)
        // and then nothing at all until its prompt: on a busy machine spares
        // went "ready" 330 to 820 ms after spawn with a blank screen, the
        // pool's ready count was wrong, and a split that took one waited
        // another 150 to 780 ms for the prompt. A shell that never draws
        // anything visible is still covered by the WARM_READY_MAX_WAIT
        // backstop below.
        if dv > 0 && self.shows_text {
            self.ready = true;
        } else if now.saturating_duration_since(self.spawned_at) >= WARM_READY_MAX_WAIT {
            self.ready = true;
            self.ready_via_backstop = true;
        }
        self.ready
    }
    /// Track this spare's output: the last `data_version` and when it moved,
    /// and the moment its screen first shows text. Returns the current
    /// `data_version`. Returns early, without touching the screen, once text
    /// has been seen, so a booted spare costs one relaxed load per call.
    pub fn watch_output(&mut self, now: std::time::Instant) -> u64 {
        let dv = self.data_version.load(std::sync::atomic::Ordering::Relaxed);
        if dv != self.last_dv {
            self.last_dv = dv;
            self.last_change = now;
            // The reader thread parses a batch before it bumps the version, so
            // the screen read here already holds whatever that batch drew.
            if !self.shows_text && screen_has_text(&self.term) {
                self.shows_text = true;
                self.text_after = Some(now.saturating_duration_since(self.spawned_at));
                crate::warm_trace!(
                    "pool: spare pane={} shows text {:.1}ms after spawn dv={}",
                    self.pane_id,
                    now.saturating_duration_since(self.spawned_at).as_secs_f64() * 1000.0,
                    dv
                );
            }
        }
        dv
    }
}

/// The pool of pre spawned spare shells that `new-window` and `split-window`
/// transplant instead of paying a shell boot.
///
/// This used to be a bare `Option<WarmPane>`: a pool of depth one. Depth one
/// is enough when creations are minutes apart and hopeless when they are not,
/// because a spare is only worth anything once its shell has finished
/// starting. Claim the single spare, refill, and the refill is a brand new
/// shell; the very next creation claims that newborn and pays its whole boot.
/// That is the alternating fast/slow pattern users see when they open several
/// windows in a row.
///
/// Spares are handed out oldest first (`pop_front`) so a claim always gets the
/// most nearly booted shell available.
#[derive(Default)]
pub struct WarmPool {
    spares: VecDeque<WarmPane>,
    /// How many spares to keep while nobody is creating anything. 0 disables
    /// the pool entirely.
    pub target: usize,
    /// Spares whose spawn has been handed to the background spawner and has
    /// not landed back in `spares` yet. Counted towards the target so a burst
    /// does not queue one spawn per loop tick.
    pub inflight: usize,
    /// Until when the pool is allowed to hold more than `target`. Set by a
    /// claim that found no ready spare, which is the only honest signal that
    /// the idle depth is too shallow for what the user is doing right now.
    surge_until: Option<std::time::Instant>,
    /// When the last claim happened, ready or not. Drives surplus trimming.
    last_claim: Option<std::time::Instant>,
    /// No spare below this pane id may be handed out any more.
    ///
    /// A creation that finds the pool empty allocates a fresh id, which is above
    /// every id the in flight refills already reserved. When those refills land,
    /// their ids are in the past: handing one out would make the visible sequence
    /// go backwards, which is what produced `%2 %3 %12 %4`. They are dropped on
    /// arrival instead.
    issued_floor: usize,
    /// The shell takes longer than [`WARM_SLOW_BOOT`] to show anything (#605:
    /// a pwsh `$PROFILE` of 4 to 5 seconds). Learned from the spares
    /// themselves: set when one shows its first text that late, or is still
    /// blank at that age; cleared when one boots faster. While set the pool
    /// never surges. See [`WarmPool::is_surging`].
    slow_shell: bool,
    /// The most spares a surge may hold. [`WARM_POOL_SURGE_MAX`] unless
    /// `PSMUX_WARM_SURGE_MAX` says otherwise ([`machine_surge_max`]).
    pub surge_max: usize,
    /// The most spares that may be booting at once, in flight or pooled and
    /// not ready ([`WarmPool::booting`]). Unlimited in a pool made with
    /// [`WarmPool::new`]; a server sets it from the processor count when it
    /// starts ([`machine_boot_cap`]).
    pub boot_cap: usize,
}

/// Default depth of the spare shell pool (`warm-pool-size`).
///
/// Not one: with a single spare every other creation in a sequence claims a
/// shell that was spawned moments earlier and pays its whole boot.
///
/// Three, not two. Measured 2026-10-08 (tests/probe_pool_depth_cold_launch.ps1,
/// six runs per depth, same binary, depth set by `PSMUX_WARM_POOL_SIZE`): a
/// cold launch, 2 s for the user to look at the prompt, then five `new-window`
/// 300 ms apart, each timed to its prompt. Depth two stalled the third and
/// fourth creation (p50 173 and 791 ms, max 535 and 918 ms); depth three and
/// four kept every one of the five at 3 to 4 ms. Three is the least memory that
/// removes the stall: one more idle pwsh and its console host, about 100 MB of
/// working set for the whole session tree. Cold launch to the first prompt did
/// not move (p50 833 / 834 / 847 ms for depth 2 / 3 / 4). Users who create
/// windows in long bursts can raise it; `set -g warm-pool-size 0` (or
/// `PSMUX_NO_WARM=1`) turns the pool off.
pub const WARM_POOL_SIZE_DEFAULT: usize = 3;

/// Hard ceiling on `warm-pool-size`. Each spare is a real shell process plus a
/// ConPTY, so an unbounded pool is an unbounded memory leak by configuration.
pub const WARM_POOL_SIZE_MAX: usize = 8;

/// Hard ceiling on the pool while it is surging, and the multiple of `target`
/// a surge is allowed to reach.
///
/// A surge exists because depth alone cannot serve a run of creations: a spare
/// takes ~400ms to become useful, so creations arriving every 20ms outrun any
/// fixed depth, and the pool refills one shell per claim while the caller needs
/// far more than one. Surging spawns the whole batch CONCURRENTLY instead, so a
/// run of creations pays one shell startup between them all rather than one
/// each. The multiple keeps a user who deliberately set `warm-pool-size 1` for
/// memory reasons from being handed eight shells.
pub const WARM_POOL_SURGE_MAX: usize = 8;
pub const WARM_POOL_SURGE_FACTOR: usize = 4;

/// The surge ceiling: `PSMUX_WARM_SURGE_MAX` when set (a support and A/B
/// knob, clamped to [`WARM_POOL_SURGE_MAX`]), else [`WARM_POOL_SURGE_MAX`].
/// A ceiling no deeper than `warm-pool-size` turns the surge off
/// ([`WarmPool::is_surging`]).
pub fn machine_surge_max() -> usize {
    std::env::var("PSMUX_WARM_SURGE_MAX")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.min(WARM_POOL_SURGE_MAX))
        .unwrap_or(WARM_POOL_SURGE_MAX)
}

/// How many spare shells may be booting at once on a machine with `cpus`
/// logical processors: one fewer than the processors, at least one.
///
/// A surge used to start all its spares (up to eight pwsh 7, about a second
/// of CPU each, at normal priority) the moment the second creation of a run
/// arrived. On a 4 vCPU machine that held every core for one to three
/// seconds, and what waited was not the claimed pane but the `psmux
/// new-window` client the user had just started: in the farm VMs (r27-pool,
/// sweep r27final1-0505) the second new-window of a run took 0.9 to 1.5 s,
/// the command itself all of it, and test_pane_startup_perf failed every run.
/// Capping concurrent boots at `processors - 1` keeps a core for the user and
/// still lets the surge grow the pool to its full target, a few shells at a
/// time, so back to back creations keep finding spares
/// (test_creation_latency_gate). A cap of half the processors, no surge at
/// all, and surges booting below normal priority were measured as well: each
/// left that gate failing (3 to 7 of 10 creations over 150 ms). Sixteen
/// processors and more allow a whole surge at once, as before.
pub fn boot_cap_for_cpus(cpus: usize) -> usize {
    cpus.saturating_sub(1).max(1)
}

/// `PSMUX_WARM_BOOT_CAP` when set (at least one), else [`boot_cap_for_cpus`]
/// of the logical processor count.
pub fn machine_boot_cap() -> usize {
    if let Some(n) = std::env::var("PSMUX_WARM_BOOT_CAP").ok().and_then(|v| v.trim().parse::<usize>().ok()) {
        return n.max(1);
    }
    boot_cap_for_cpus(std::thread::available_parallelism().map(|n| n.get()).unwrap_or(WARM_POOL_SURGE_MAX * 2))
}

/// How long a surge allowance outlives the claim that triggered it. Long enough
/// to cover a human run of window opening, short enough that the memory comes
/// back while they are still looking at the result.
pub const WARM_SURGE_HOLD: std::time::Duration = std::time::Duration::from_secs(5);

/// A shell that needs this long to draw its first text is too slow for a
/// surge to help (#605).
///
/// A surge spawns up to [`WARM_POOL_SURGE_MAX`] spares at once, at the class
/// of the panes being created, so that a run of creations shares one shell
/// startup. That only pays when a spare boots well inside [`WARM_SURGE_HOLD`].
/// pwsh 7 with no profile draws its prompt in about 0.4 s, and 1.2 to 1.4 s
/// inside a surge. With a `$PROFILE` of four seconds, each surge spare is four
/// seconds of CPU, the batch outlives the surge window, and the trim then kills
/// the surplus before any of it was used: measured in a 4 CPU VM, eight
/// sessions of nine panes each spawned 208 spares for 72 panes, trimmed 110 of
/// them, held the CPU at 100% throughout, and split prompts took up to 32 and
/// 40 s while the user's pane fought the surge for the CPU.
///
/// Five seconds, not three: in the farm VMs a profile free pwsh spare booting
/// beside a surge was sometimes still blank at 3 s, which turned the surge off
/// for a fast shell (#661 suite p50 54 ms on master, 281 to 430 ms with 3 s).
/// The slow profile spares of #605 drew their prompt 4 to 30 s after spawn,
/// most of them 6 to 9 s.
pub const WARM_SLOW_BOOT: std::time::Duration = std::time::Duration::from_millis(5000);

/// How close together two claims have to be to count as a run.
///
/// A surge needs a RUN: a claim with another claim just before it (see
/// [`WarmPool::note_claim`]). A lone claim is not a burst, and treating it as
/// one has a measured cost: a cold `new-session` misses by definition (its only
/// spare is newborn), and surging there fired eight shell spawns alongside the
/// session's own starting shell and made startup ~100ms slower.
pub const WARM_BURST_WINDOW: std::time::Duration = std::time::Duration::from_millis(1500);

/// Resolve the boot time pool depth: `PSMUX_NO_WARM` wins (0), then
/// `PSMUX_WARM_POOL_SIZE` (clamped), then the compiled default. The config
/// option `warm-pool-size` overrides this once the config has been parsed.
pub fn default_warm_pool_size() -> usize {
    if std::env::var("PSMUX_NO_WARM").map(|v| v == "1" || v == "true").unwrap_or(false) {
        return 0;
    }
    std::env::var("PSMUX_WARM_POOL_SIZE")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.min(WARM_POOL_SIZE_MAX))
        .unwrap_or(WARM_POOL_SIZE_DEFAULT)
}

impl WarmPool {
    pub fn new(target: usize) -> Self {
        Self { spares: VecDeque::new(), target, inflight: 0, surge_until: None, last_claim: None, issued_floor: 0, slow_shell: false, surge_max: WARM_POOL_SURGE_MAX, boot_cap: usize::MAX }
    }
    /// Claim the oldest spare whatever its state. Used by the shrink and
    /// teardown paths, which only want the process handle back.
    pub fn take(&mut self) -> Option<WarmPane> {
        self.spares.pop_front()
    }
    /// Hand a spare to a creation. Returns it and whether it was ready.
    ///
    /// Readiness decides WHICH spare is handed out, never whether a spare is
    /// handed out at all. A warming spare still beats a cold spawn: it is
    /// already some way into its shell startup and costs no `CreateProcess`.
    /// Gating the claim on readiness outright made a cold `new-session` 330ms
    /// slower, because its one and only spare is by definition newborn.
    ///
    /// What readiness buys is correct ACCOUNTING. An unready claim is reported
    /// to [`WarmPool::note_claim`] as a miss, which opens a surge window, and
    /// it is the surge that turns a run of creations from "one shell startup
    /// each" into "one shell startup between them all".
    pub fn claim(&mut self) -> (Option<WarmPane>, bool) {
        // #450: a spare's shell can die while it idles here. A corpse must
        // never be handed out, and must not sit in the pool occupying a slot
        // that would otherwise be refilled with a working shell.
        self.reap_dead();
        let now = std::time::Instant::now();
        for wp in self.spares.iter_mut() {
            wp.refresh_ready(now);
        }
        // ALWAYS the front, which `push` keeps as the lowest pane id. Two
        // reasons, and they happen to agree:
        //
        //  - Pane ids must be handed out in creation order. A spare's id is
        //    allocated when it is SPAWNED, because it is planted in the shell's
        //    environment as TMUX_PANE and a child's environment cannot be
        //    rewritten later. So the claim order IS the visible id order, and
        //    anything other than lowest-id-first shows up as shuffled ids.
        //  - The lowest id is also the earliest spawned, hence the furthest
        //    through its shell startup, which is the one worth handing over.
        //
        // Picking the first READY spare instead looked equivalent and was not:
        // spares are spawned concurrently, so they neither land nor become
        // ready in id order. Ten splits in a row came out
        // %2 %3 %4 %5 %12 %9 %11 %6 %7 %8.
        let wp = self.spares.pop_front();
        if let Some(ref w) = wp {
            // Handing this id out puts every lower id in the past, exactly as a
            // cold spawn taking `next_pane_id` does, so record it as issued.
            //
            // The pool is sorted and this took its front, so normally the id
            // handed out IS the lowest outstanding one and this changes
            // nothing. It matters when the pool ran dry: refills are spawned
            // concurrently and land in whatever order the OS finishes them, so
            // a claim that waited for an in flight spare can be handed the
            // FIRST one to land rather than the lowest, and the lower ids are
            // still on their way. Without this they landed afterwards, passed
            // `push` because the floor had never moved, and were handed to the
            // next creation: a burst of five new windows came out
            // `%2 %3 %4 %11 %9`. `set_issued_floor` was only ever called on the
            // cold spawn path, which is the one case where no spare is handed
            // out at all.
            self.note_issued(w.pane_id);
        }
        let was_ready = wp.as_ref().map(|w| w.ready).unwrap_or(false);
        (wp, was_ready)
    }
    /// How many spares have finished starting. Does not recompute readiness;
    /// call after [`WarmPool::refresh_all`] or a [`WarmPool::claim`].
    /// Trace only: every pooled spare as a [WarmPane::trace_token].
    pub fn trace_tokens(&self) -> String {
        let now = std::time::Instant::now();
        self.spares.iter().map(|w| w.trace_token(now)).collect::<Vec<_>>().join(" ")
    }
    pub fn ready_len(&self) -> usize {
        self.spares.iter().filter(|w| w.ready).count()
    }
    /// Recompute readiness for every spare. Returns how many just flipped to
    /// ready, so the caller can trace the edge.
    ///
    /// Also learns the shell's boot time ([`WarmPool::learn_boot`]): spares
    /// the backstop already called ready are still watched until they show
    /// text, since the slow shells are precisely the ones that outlive it.
    pub fn refresh_all(&mut self, now: std::time::Instant) -> usize {
        let mut flipped = 0;
        let mut verdicts = Vec::new();
        for wp in self.spares.iter_mut() {
            if !wp.ready && wp.refresh_ready(now) {
                flipped += 1;
            }
            // An idle spare at its prompt holds ~94 MB of working set it
            // touched once while starting; hand it back (`crate::spare_boot`).
            if wp.ready && wp.shows_text && !wp.trimmed {
                if let Some(after) = crate::spare_boot::trim_after() {
                    if now.saturating_duration_since(wp.last_change) >= after {
                        wp.trimmed = true;
                        if let Some(pid) = wp.child_pid {
                            crate::spare_boot::trim_now(pid);
                        }
                    }
                }
            }
            if !wp.measures_boot {
                continue;
            }
            if !wp.shows_text {
                wp.watch_output(now);
            }
            let age = now.saturating_duration_since(wp.spawned_at);
            // Each boot votes once: `take` leaves `None` behind, and a blank
            // spare stops voting once it has voted slow.
            if let Some(t) = wp.text_after.take() {
                wp.measures_boot = false;
                verdicts.push((wp.pane_id, Some(t), age));
            } else if !wp.shows_text && age >= WARM_SLOW_BOOT {
                wp.measures_boot = false;
                verdicts.push((wp.pane_id, None, age));
            }
        }
        for (id, text_after, age) in verdicts {
            if self.learn_boot(text_after, age) {
                crate::warm_trace!(
                    "pool: shell boot {} (spare pane={} text_after={:?} age={:.0}ms), surge {}",
                    if self.slow_shell { "SLOW" } else { "fast" },
                    id,
                    text_after.map(|t| t.as_millis()),
                    age.as_secs_f64() * 1000.0,
                    if self.slow_shell { "off" } else { "on" }
                );
            }
        }
        flipped
    }
    /// Record that a creation wanted a spare. `satisfied` is false when no
    /// ready spare was available.
    ///
    /// A surge opens only when the claim follows another claim within
    /// [`WARM_BURST_WINDOW`]: one claim on its own is an isolated creation, not
    /// a run, and over-reacting to it costs startup time for no benefit (a cold
    /// `new-session` misses by definition).
    ///
    /// Given a run, the second claim of it opens the surge, and every further
    /// claim of it holds the window open (#661).
    ///
    ///  - OPENING on the second claim, whatever the pool still holds. The
    ///    surge used to wait for a miss or for the claim that took the last
    ///    ready spare, which is the third claim of a run at the default depth
    ///    of three. A spare under a surge takes 1.2 to 1.4 s to show its prompt
    ///    on a quiet machine and longer under load, so starting the batch one
    ///    creation later left the fourth to sixth splits of a run 250 ms apart
    ///    on blank panes: 2 to 3 slow splits per run on a quiet machine, 3
    ///    under load, where opening on the second claim gave 1 to 2 and 2.
    ///    A lone creation still never surges.
    ///  - the run CONTINUING while a surge is serving it. The surge used to
    ///    decay from the last MISS, so a run the surge was serving well renewed
    ///    nothing: five seconds after the single miss that opened it,
    ///    [`WarmPool::trim_surplus`] killed six ready spares in the middle of a
    ///    run of splits arriving every ~265ms, and the pool fell straight back
    ///    to alternating one ready spare with none, ie the defect the pool
    ///    exists to remove. The window now decays from the last CREATION, which
    ///    is what [`WARM_SURGE_HOLD`] always described, so the surplus still
    ///    comes back five seconds after the user stops creating panes and idle
    ///    memory is unchanged.
    pub fn note_claim(&mut self, _satisfied: bool) {
        let now = std::time::Instant::now();
        let following_another = self
            .last_claim
            .map(|t| now.saturating_duration_since(t) <= WARM_BURST_WINDOW)
            .unwrap_or(false);
        self.last_claim = Some(now);
        if following_another {
            self.surge_until = Some(now + WARM_SURGE_HOLD);
        }
    }
    /// Forget every claim so far. A server's own first window takes the early
    /// spare through the claim path, and counting that as a claim made the
    /// user's first `new-window` a "burst" and fired a full surge of shells
    /// beside it.
    pub fn forget_claims(&mut self) {
        self.last_claim = None;
        self.surge_until = None;
    }
    /// A surge needs room to grow: on a machine whose ceiling
    /// ([`WarmPool::surge_max`]) is no deeper than the configured depth there
    /// is nothing to add, and calling it a surge anyway would only boot the
    /// ordinary refills at normal class, beside the panes being created.
    pub fn is_surging(&self) -> bool {
        !self.slow_shell
            && self.surge_max > self.target
            && matches!(self.surge_until, Some(t) if std::time::Instant::now() < t)
    }
    /// Spares still booting: in flight, or pooled and not ready.
    pub fn booting(&self) -> usize {
        self.inflight + (self.len() - self.ready_len())
    }
    /// Whether the pool has learned that its shell boots slower than
    /// [`WARM_SLOW_BOOT`]. A slow shell never surges, and its refills keep
    /// booting below the panes the user is waiting on.
    pub fn slow_shell(&self) -> bool {
        self.slow_shell
    }
    /// Learn the shell's boot time from one spare: the first text it drew
    /// (`text_after`), or how long it has been blank. Returns true when the
    /// verdict changed.
    ///
    /// The latest boot decides, either way: the verdict follows a profile
    /// that was edited, or a machine that went quiet.
    pub fn learn_boot(&mut self, text_after: Option<std::time::Duration>, age: std::time::Duration) -> bool {
        let slow = match text_after {
            Some(t) => t >= WARM_SLOW_BOOT,
            None if age >= WARM_SLOW_BOOT => true,
            None => return false,
        };
        let changed = slow != self.slow_shell;
        self.slow_shell = slow;
        changed
    }
    /// Expire the surge window now. Tests need this because the real one lasts
    /// [`WARM_SURGE_HOLD`], and a unit test must not sleep for five seconds.
    #[cfg(test)]
    pub fn end_surge_for_test(&mut self) {
        self.surge_until = None;
    }
    /// Forget that a claim ever happened, so the next one is not read as part of
    /// a run. Tests need this because the real gap is [`WARM_BURST_WINDOW`] and
    /// a unit test must not sleep for a second and a half.
    #[cfg(test)]
    pub fn forget_last_claim_for_test(&mut self) {
        self.last_claim = None;
    }
    /// How many spares the pool should be holding right now. `standby` caps a
    /// `__warm__` helper at one: it creates no windows of its own, so spares
    /// beyond the one its claimant will want first are pure idle memory, and a
    /// standby never surges.
    pub fn effective_target(&self, standby: bool) -> usize {
        if self.target == 0 {
            return 0;
        }
        if standby {
            return self.target.min(1);
        }
        if self.is_surging() {
            return self
                .target
                .saturating_mul(WARM_POOL_SURGE_FACTOR)
                .min(self.surge_max.min(WARM_POOL_SURGE_MAX))
                .max(self.target);
        }
        self.target
    }
    /// Release spares held only because of a surge that has now expired.
    pub fn trim_surplus(&mut self) -> usize {
        if self.is_surging() {
            return 0;
        }
        self.trim_to(self.target)
    }
    /// Kill spares beyond `keep`, NEWEST first: the oldest spares are the ones
    /// whose startup is furthest along, so dropping them would throw away the
    /// 400ms the pool just spent making them useful.
    pub fn trim_to(&mut self, keep: usize) -> usize {
        let mut killed = 0;
        while self.spares.len() > keep {
            if let Some(mut wp) = self.spares.pop_back() {
                wp.child.kill().ok();
                killed += 1;
            } else {
                break;
            }
        }
        killed
    }
    /// Return a freshly spawned spare to the pool, keeping the pool sorted by
    /// pane id.
    ///
    /// Sorted, not appended: refills are spawned concurrently, so they finish
    /// and land in whatever order the OS gets round to them, which is not the
    /// order their ids were allocated in. Appending would make the front of the
    /// queue the first spare to LAND rather than the first to have been created,
    /// and [`WarmPool::claim`] hands out the front. The pool is at most
    /// [`WARM_POOL_SURGE_MAX`] deep, so the insert is a walk over a handful of
    /// entries.
    pub fn push(&mut self, mut wp: WarmPane) {
        // Its id is already in the past: a creation that found the pool empty
        // has since taken a higher one. Handing this out would walk the visible
        // sequence backwards. See `issued_floor`.
        if wp.pane_id < self.issued_floor {
            crate::warm_trace!(
                "pool: refused spare pane={} pid={:?} below floor {}",
                wp.pane_id, wp.child_pid, self.issued_floor
            );
            if let Some(pid) = wp.child_pid {
                crate::platform::process_kill::kill_pid_tree(pid);
            }
            wp.child.kill().ok();
            return;
        }
        let at = self
            .spares
            .iter()
            .position(|w| w.pane_id > wp.pane_id)
            .unwrap_or(self.spares.len());
        self.spares.insert(at, wp);
    }
    /// Record that `id` has been handed out, so every spare below it is refused
    /// on arrival by [`WarmPool::push`].
    ///
    /// Raises the floor and nothing else. The pooled spares are left alone on
    /// purpose: this is called from [`WarmPool::claim`], which has just taken
    /// the front of a pool kept sorted by id, so nothing below what it handed
    /// out is still in there. The caller that needs the pooled spares dropped
    /// too is [`WarmPool::set_issued_floor`].
    fn note_issued(&mut self, id: usize) {
        if id > self.issued_floor {
            self.issued_floor = id;
        }
    }
    /// Refuse every spare below `id` from now on, and drop the pooled ones.
    /// Called by a creation that is about to allocate `id` for itself because no
    /// spare was available. Returns how many pooled spares were discarded.
    pub fn set_issued_floor(&mut self, id: usize) -> usize {
        if id <= self.issued_floor {
            return 0;
        }
        self.issued_floor = id;
        let before = self.spares.len();
        let floor = id;
        let mut dropped = VecDeque::new();
        while let Some(mut wp) = self.spares.pop_front() {
            if wp.pane_id < floor {
                wp.child.kill().ok();
            } else {
                dropped.push_back(wp);
            }
        }
        self.spares = dropped;
        before - self.spares.len()
    }
    /// Give the lowest reserved pane id to a creation that cannot use a spare
    /// (it runs a command, has `-e`, or the default shell is dynamic), and
    /// retire only the one spare that held it.
    ///
    /// Such a creation used to take `next_pane_id`, which is above every id the
    /// pooled spares reserved, so [`WarmPool::set_issued_floor`] then had to kill
    /// the WHOLE pool and the refill booted three fresh shells beside the
    /// command the user was waiting on: `new-window cmd` and `split-window cmd`
    /// reached their command ~200 ms later than with the pool off. Taking the
    /// front spare's id instead keeps the visible sequence in creation order
    /// (the front is the lowest outstanding id) and leaves every other spare
    /// valid.
    ///
    /// Only when nothing is in flight: a refill still inside `CreateProcessW`
    /// may hold a lower id than the front, and handing out the front would put
    /// that one in the past. The caller falls back to `next_pane_id` and
    /// [`WarmPool::set_issued_floor`] then, as before.
    pub fn yield_front_id(&mut self) -> Option<usize> {
        if self.inflight > 0 {
            return None;
        }
        let mut wp = self.spares.pop_front()?;
        let id = wp.pane_id;
        // Retired exactly as `set_issued_floor` retires a spare.
        wp.child.kill().ok();
        self.note_issued(id);
        Some(id)
    }
    pub fn issued_floor(&self) -> usize {
        self.issued_floor
    }
    pub fn len(&self) -> usize {
        self.spares.len()
    }
    pub fn is_empty(&self) -> bool {
        self.spares.is_empty()
    }
    /// How many more spares should be spawned right now, counting the ones
    /// already being spawned in the background.
    pub fn deficit(&self) -> usize {
        self.deficit_for(self.target)
    }
    /// `deficit` against a target other than the configured one. Callers pass
    /// [`WarmPool::effective_target`], which is what applies the standby cap and
    /// the surge allowance.
    pub fn deficit_for(&self, target: usize) -> usize {
        target.saturating_sub(self.spares.len() + self.inflight)
    }
    pub fn iter(&self) -> std::collections::vec_deque::Iter<'_, WarmPane> {
        self.spares.iter()
    }
    pub fn iter_mut(&mut self) -> std::collections::vec_deque::IterMut<'_, WarmPane> {
        self.spares.iter_mut()
    }
    /// Kill and drop every spare. Used by every "the pool is now stale or the
    /// server is going away" site; leaving a spare behind here is how orphan
    /// shells get created.
    pub fn kill_all(&mut self) {
        let n = self.spares.len();
        // The tree, not just the direct child: a spare's shell can already
        // have children of its own, and TerminateProcess on the parent alone
        // leaves those running (#686). One process snapshot for every spare:
        // a tree kill per spare walked the whole process table each time, 9
        // to 11 ms a walk, three walks on every kill-session with the default
        // pool.
        if n > 0 {
            let mut children: Vec<&mut Box<dyn portable_pty::Child>> =
                self.spares.iter_mut().map(|wp| &mut wp.child).collect();
            crate::platform::process_kill::kill_process_trees_batch(&mut children);
        }
        self.spares.clear();
        if n > 0 {
            crate::warm_trace!("pool: killed {n} pooled spare(s)");
        }
    }
    /// Empty the pool now and kill what was in it on a thread of its own.
    ///
    /// For a respawn on a live server (a claim adopting the client's
    /// environment, an option change): the stale spares must leave the pool
    /// before anything can claim them, but killing them is a process table
    /// walk plus a pseudoconsole close each, and doing it on the loop thread
    /// held up the claimed session's first frame by 15 to 20 ms. Each one is
    /// registered with the in flight reaper until it is dead, so a teardown
    /// that starts meanwhile still kills it. Teardown itself keeps using
    /// [`WarmPool::kill_all`], which finishes before the process exits.
    pub fn retire_all(&mut self) -> usize {
        let mut spares: Vec<WarmPane> = self.spares.drain(..).collect();
        let n = spares.len();
        if n == 0 {
            return 0;
        }
        let ids: Vec<usize> = spares.iter().map(|w| w.pane_id).collect();
        let mut tearing_down = false;
        for wp in &spares {
            crate::warm_pane_sync::inflight::issue(wp.pane_id);
            if !crate::warm_pane_sync::inflight::record_pid(wp.pane_id, wp.child_pid) {
                tearing_down = true;
            }
        }
        if tearing_down {
            // Teardown has begun and is waiting on these ids: kill here.
            let mut children: Vec<&mut Box<dyn portable_pty::Child>> =
                spares.iter_mut().map(|w| &mut w.child).collect();
            crate::platform::process_kill::kill_process_trees_batch(&mut children);
            for id in &ids {
                crate::warm_pane_sync::inflight::release(*id);
            }
            return n;
        }
        let started = std::thread::Builder::new()
            .name("psmux-retire-spares".into())
            .spawn(move || {
                let mut children: Vec<&mut Box<dyn portable_pty::Child>> =
                    spares.iter_mut().map(|w| &mut w.child).collect();
                crate::platform::process_kill::kill_process_trees_batch(&mut children);
                drop(spares);
                for id in ids {
                    crate::warm_pane_sync::inflight::release(id);
                }
            });
        if started.is_err() {
            // No thread: nothing else will release those ids, and the spares
            // went with the closure. The reaper still holds their pids.
            crate::warm_trace!("pool: retire thread failed to start");
        }
        n
    }
    /// Drop spares whose shell died while idling (#450). Returns how many were
    /// removed so the caller can decide whether to log.
    pub fn reap_dead(&mut self) -> usize {
        let before = self.spares.len();
        self.spares.retain_mut(|wp| matches!(wp.child.try_wait(), Ok(None)));
        before - self.spares.len()
    }
}

/// A pane extracted from this session for cross-session forwarding.
/// The real ConPTY stays alive here; I/O is tunneled over TCP to the target.
pub struct ForwardedPane {
    pub master: Box<dyn MasterPty>,
    pub child: Box<dyn portable_pty::Child>,
    pub listener_port: u16,
    pub pid: Option<u32>,
    pub title: String,
    pub rows: u16,
    pub cols: u16,
    /// Handle to the forwarding threads (so we can abort on kill).
    pub shutdown: Arc<std::sync::atomic::AtomicBool>,
    /// Set by the forwarding thread once the target session connected the
    /// I/O tunnel.
    pub accepted: Arc<std::sync::atomic::AtomicBool>,
    /// Set by the forwarding thread when the tunnel closed: the target dropped
    /// the proxy pane or its server ended. Nobody can see or type into the
    /// pane after that, so the reaper ends its child.
    pub tunnel_closed: Arc<std::sync::atomic::AtomicBool>,
    /// When the pane was extracted, for the accept timeout.
    pub created: std::time::Instant,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LayoutKind { Horizontal, Vertical }

pub enum Node {
    Leaf(Pane),
    Split { kind: LayoutKind, sizes: Vec<u16>, children: Vec<Node> },
}

pub struct Window {
    pub root: Node,
    pub active_path: Vec<usize>,
    pub name: String,
    pub id: usize,
    /// Actual tmux-style window geometry, independent from any client viewport.
    pub area: Rect,
    /// Per-window `window-size` override. `resize-window` sets this to manual.
    pub window_size: Option<String>,
    /// Window scoped options written by `set-option -w -t <window>` (#648).
    ///
    /// tmux keeps one option table per window plus a `global_w_options` table,
    /// and `options_get` walks from the window's table to the global one
    /// (options.c). psmux had only the global store, so `-w` and `-g` selected
    /// the same map: a write aimed at one window landed on every window AND on
    /// the global, which is how the reporter's later panes inherited
    /// `remain-on-exit on` and stopped closing.
    ///
    /// A name present here overrides the global store for THIS window only. A
    /// missing name inherits, so `set -w -u` is just a removal and the window
    /// goes back to following the global value. Reads go through
    /// `crate::server::options::window_local_option` (borrowing, for the
    /// render loop) or `resolve_window_option` (owning, for reporting).
    pub window_options: std::collections::HashMap<String, String>,
    /// Activity flag: set when pane output is received while window is not active
    pub activity_flag: bool,
    /// Bell flag: set when a bell (\x07) is detected in a pane
    pub bell_flag: bool,
    /// Silence flag: set when no output for monitor-silence seconds
    pub silence_flag: bool,
    /// Last output timestamp for silence detection
    pub last_output_time: std::time::Instant,
    /// Last observed combined data_version for activity detection
    pub last_seen_version: u64,
    /// True when the user has manually renamed this window (auto-rename won't override).
    /// Cleared when `set automatic-rename on` is explicitly set.
    pub manual_rename: bool,
    /// The last named layout applied, plus one (0: none yet, tmux
    /// `lastlayout == -1`). See `layout::cycle_layout`.
    pub layout_index: usize,
    /// Per-pane MRU (most-recently-used) order: pane IDs ordered by recency.
    /// Front = most recently focused.  Used for:
    ///  - Directional navigation tie-breaking (issue #70)
    ///  - Focus selection after kill-pane (issue #71)
    pub pane_mru: Vec<usize>,
    /// Per-window zoom state (tmux parity: each window tracks its own zoom independently).
    /// When `Some(...)`, one pane in this window is zoomed; the vec stores saved split sizes
    /// for restoration on unzoom.
    pub zoom_saved: Option<Vec<(Vec<usize>, Vec<u16>)>>,
    /// If this window is a linked reference, stores the source window ID it was linked from.
    pub linked_from: Option<usize>,
    /// Floating panes overlaid ABOVE this window's tiled layout (tmux `new-pane`).
    /// Unlike a popup (a modal `Mode`), floating panes are persistent and coexist
    /// with the tiled panes. Drawn in order, so later entries stack on top.
    pub floating: Vec<FloatingPane>,
    /// Index into `floating` of the pane currently holding input focus, if any.
    /// When `None`, input goes to the tiled active pane.
    pub floating_focus: Option<usize>,
}

/// A floating pane: a PTY-backed pane rendered as a positioned overlay above the
/// tiled layout (tmux `new-pane`). Reuses the full `Pane` infrastructure
/// (vt100 parsing, ConPTY I/O, screen serialization) exactly like popups do,
/// but is persistent, positioned, movable, and resizable rather than modal.
pub struct FloatingPane {
    pub pane: Pane,
    /// Top-left position within the window content area (0-based cols/rows).
    pub x: u16,
    pub y: u16,
    /// Outer size in cells, including the 1-cell border on each side.
    pub w: u16,
    pub h: u16,
    /// Border line style: a `pane-border-lines` value
    /// (single/double/heavy/simple/none). Empty or "single" => default single.
    pub border: String,
    /// Unique pane id (shares the `next_pane_id` space with tiled panes).
    pub id: usize,
    pub title: String,
    /// Last `-P` position keyword (top-left/centre/...), kept so the float can
    /// be re-anchored when the terminal is resized. `None` for explicit coords.
    pub position: Option<String>,
    /// new-pane -s/-S/-R: this float's own styles.
    pub styles: FloatStyles,
}

/// A floating pane's own styles (tmux new-pane, cmd-split-window.c): `-s`
/// sets its window-style and window-active-style, `-S` its
/// pane-active-border-style, `-R` its pane-border-style. Empty means the
/// session's option applies.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FloatStyles {
    pub style: String,
    pub active_border: String,
    pub border: String,
}

/// What new-pane carries beyond position and size: `-e` variables for the new
/// process and the float's own styles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FloatExtras {
    pub env: Vec<(String, String)>,
    pub styles: FloatStyles,
}

/// A menu item for display-menu
#[derive(Clone)]
pub struct MenuItem {
    pub name: String,
    pub key: Option<char>,
    pub command: String,
    pub is_separator: bool,
}

/// A parsed menu structure
#[derive(Clone)]
pub struct Menu {
    pub title: String,
    pub items: Vec<MenuItem>,
    pub selected: usize,
    pub x: Option<i16>,
    pub y: Option<i16>,
}

/// Hook definition - command to run on certain events
#[derive(Clone)]
pub struct Hook {
    pub name: String,
    pub command: String,
}

// PopupPty has been removed: popups now store an actual Pane
// (see src/popup.rs for the popup-as-pane architecture).

/// Owned command and directions for one pipe-pane invocation.
pub struct PipePaneState {
    pub pane_id: usize,
    pub process: Option<std::process::Child>,
    pub input: Option<std::process::ChildStdout>,
    pub pending: Option<Vec<u8>>,
    // The registry holds the writer until reader EOF; dropping it closes
    // child stdin so the child can exit.
    pub output: Option<std::sync::Weak<Mutex<Box<dyn std::io::Write + Send>>>>,
}

impl Drop for PipePaneState {
    fn drop(&mut self) {
        if let Some(output) = self.output.take().and_then(|w| w.upgrade()) {
            crate::pipe_pane::remove_writer(&PIPE_WRITERS, &PIPE_PANE_COUNT, &output);
        }
        // Never acquire the sink mutex: its pane reader may be blocked in a
        // write. Killing our child can release that write; stopping must not wait.
        self.input.take();
        if let Some(child) = self.process.as_mut() {
            // The command runs under the run shell (pwsh -Command), so the
            // process that holds the pipe is usually a grandchild. Killing only
            // the shell left that grandchild holding the inherited stdin, and
            // a pane reader blocked writing to it stayed frozen after stop.
            // Only while the shell is still running: our Child handle keeps its
            // pid from being reused, and a shell that already exited is done.
            if matches!(child.try_wait(), Ok(None)) {
                crate::platform::process_kill::kill_pid_tree(child.id());
            }
            let _ = child.kill();
            let _ = child.try_wait();
        }
    }
}

/// Wait-for channel state (see server/wait_for.rs).
#[derive(Default)]
pub struct WaitChannel {
    pub locked: bool,
    /// A `-S` with nobody waiting, latched for the next wait.
    pub woken: bool,
    pub waiters: Vec<std::sync::Arc<crate::server::wait_for::Waiter>>,
    /// `-L` callers queued behind the lock, first come first served.
    pub lockers: std::collections::VecDeque<std::sync::Arc<crate::server::wait_for::Waiter>>,
}

pub enum Mode {
    Passthrough,
    Prefix { armed_at: Instant },
    CommandPrompt { input: String, cursor: usize },
    WindowChooser { selected: usize, tree: Vec<crate::session::TreeEntry> },
    RenamePrompt { input: String },
    RenameSessionPrompt { input: String },
    CopyMode,
    PaneChooser { opened_at: Instant },
    /// Interactive menu mode
    MenuMode { menu: Menu },
    /// Popup window running a command.
    /// Interactive popups store a real `Pane` (same type as tiled panes),
    /// inheriting all pane features: vt100 parsing, colors, PTY I/O.
    PopupMode { 
        command: String, 
        output: String, 
        process: Option<std::process::Child>,
        width: u16,
        height: u16,
        /// When the popup closes: `-E`, `-EE`, `-k` and `-K`.
        close: crate::popup::PopupClose,
        /// Optional: full Pane powering the popup (for interactive programs)
        popup_pane: Option<Pane>,
        /// Scroll offset for static text popups (lines from top)
        scroll_offset: u16,
        /// Frame title, border lines and styles (#792). Every renderer reads
        /// the frame through `crate::popup::popup_frame_for`.
        look: crate::popup::PopupLook,
    },
    /// Confirmation prompt before command
    ConfirmMode {
        prompt: String,
        command: String,
        input: String,
        /// `-c`: the key that runs the command (`y` by default).
        key: char,
        /// `-y`: Enter runs it too.
        default_yes: bool,
    },
    /// Copy-mode search input
    CopySearch {
        prompt: crate::prompt::Prompt,
        forward: bool,
    },
    /// Copy-mode goto-line input (tmux `window_copy_goto_line`)
    CopyGoto {
        prompt: crate::prompt::Prompt,
    },
    /// A `command-prompt` opened by a copy mode key table binding; the pane
    /// stays in copy mode while it is open (see `crate::copy_prompt`).
    CopyCommandPrompt(Box<crate::copy_prompt::CopyCommandPrompt>),
    /// Big clock display (tmux clock-mode)
    ClockMode,
    /// Interactive buffer chooser (prefix =)
    BufferChooser { selected: usize },
    /// Window index prompt (prefix ') — jump to window by number
    WindowIndexPrompt { input: String },
    /// Interactive option editor (tmux 3.2+ customize-mode)
    CustomizeMode {
        options: Vec<(String, String, String)>,
        selected: usize,
        scroll_offset: usize,
        /// The prompt that is open over the list, if any.
        prompt: Option<CustomizePrompt>,
        /// What that prompt holds: its text, cursor, vi mode and what C-w
        /// cut. It takes its keys through `crate::prompt::Prompt`, as every
        /// prompt does.
        edit: crate::prompt::Prompt,
        filter: String,
        /// The last search, which `n` and `N` repeat.
        search: String,
    },
}

/// The prompts customize-mode opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CustomizePrompt {
    /// The value of the selected option (Enter).
    Value,
    /// `(search) `, which selects the next option whose name holds the text.
    Search,
    /// `(filter) `, which leaves only the options whose name holds the text.
    Filter,
}

impl CustomizePrompt {
    /// Its name in a frame and in `customize-prompt`.
    pub fn name(self) -> &'static str {
        match self {
            CustomizePrompt::Value => "value",
            CustomizePrompt::Search => "search",
            CustomizePrompt::Filter => "filter",
        }
    }

    /// The prompt `name` stands for.
    pub fn from_name(name: &str) -> Option<Self> {
        [CustomizePrompt::Value, CustomizePrompt::Search, CustomizePrompt::Filter]
            .into_iter()
            .find(|p| p.name() == name)
    }
}

impl Mode {
    /// True while the focused pane is in copy mode, whichever copy mode prompt
    /// happens to be open. `copy_mode::in_copy_mode` is this question asked
    /// about a whole `AppState`; this is it asked about the field alone, which
    /// is what a caller holding `&mut app.windows` needs, since a call taking
    /// `&AppState` would borrow the rest of the state along with it.
    pub fn in_copy(&self) -> bool {
        matches!(self, Mode::CopyMode | Mode::CopySearch { .. } | Mode::CopyGoto { .. } | Mode::CopyCommandPrompt(_))
    }
}

/// The `sixel` option: when the client writes pane images to the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SixelMode {
    /// Never.
    Off,
    /// Always, whatever the terminal said. tmux gets the same override from
    /// `terminal-features` listing `sixel` (tty-term.c:619).
    On,
    /// Only when the terminal's DA1 reply lists sixel, which is all tmux does
    /// (tty-keys.c:1528, tty.c:2191).
    Auto,
}

impl SixelMode {
    /// The values in tmux's choice order: a toggle swaps the first two and
    /// leaves `auto` alone (options_from_string_choice in options.c).
    pub const CHOICES: &'static [&'static str] = &["off", "on", "auto"];

    /// `on` and `off` keep the spellings the boolean option took.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "false" | "0" | "no" => Some(Self::Off),
            "on" | "true" | "1" | "yes" => Some(Self::On),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SelectionMode { Char, Line, Rect }

/// Per-pane copy mode state, saved/restored on pane focus changes to provide
/// tmux-style pane-local copy mode.
#[derive(Clone)]
pub struct CopyModeState {
    pub anchor: Option<(u16, u16)>,
    pub anchor_scroll_offset: usize,
    pub pos: Option<(u16, u16)>,
    pub scroll_offset: usize,
    pub selection_mode: SelectionMode,
    pub search_query: String,
    pub count: Option<usize>,
    pub search_matches: Vec<(usize, u16, u16)>,
    pub search_idx: usize,
    pub search_forward: bool,
    pub find_char_pending: Option<u8>,
    pub text_object_pending: Option<u8>,
    pub register_pending: bool,
    pub register: Option<char>,
    /// Mark and last-jump are pane-local like the rest of copy state (#498)
    pub mark: Option<(usize, u16, u16)>,
    pub last_jump: Option<(u8, char)>,
    /// tmux's `lastcx` and `lastsx` (see `AppState::copy_last_col`).
    pub last_col: (u16, u16),
    /// `toggle-position` is pane-local too, so a pane parked in copy mode keeps
    /// its own answer while another pane is focused (#704)
    pub hide_position: bool,
    /// `copy-mode -e` (tmux's `scroll_exit`), pane-local like `hide_position`
    pub scroll_exit: bool,
    /// true when the pane was in CopySearch (not CopyMode)
    pub in_search: bool,
    /// search input buffer (only meaningful when in_search == true)
    pub search_input: String,
    /// search direction for CopySearch
    pub search_input_forward: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FocusDir { Left, Right, Up, Down }

/// One cached `#(command)` expansion: the last output plus the state of any
/// in-flight background worker refreshing it.
#[derive(Clone)]
pub struct ShellEntry {
    /// When `value` was last refreshed; the TTL base for re-running the command.
    pub at: std::time::Instant,
    /// Last run's stdout (trimmed); empty on failure or before the first result.
    pub value: String,
    /// A background worker for this command is currently in flight.
    pub running: bool,
}

/// Where a mouse event happened, as tmux's format variables for it report
/// (format.c format_cb_mouse_x / _y / _status_line / _status_range).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MouseFormat {
    /// Pane relative cell for a pane event; for a status line event the
    /// column and the line within the status lines.
    pub x: u16,
    pub y: u16,
    /// The pane a pane event happened in.
    pub pane: Option<usize>,
    /// The status line a status event happened on (0 is the first).
    pub status_line: Option<u16>,
    /// `#{mouse_status_range}`: the range type, or a user range's argument;
    /// None outside every range.
    pub status_range: Option<String>,
}

pub struct AppState {
    pub windows: Vec<Window>,
    pub active_idx: usize,
    /// While a -t target is applied (a CtrlReq::Targeted request), holds the
    /// REAL user-visible active window index saved before the switch.
    /// Format evaluation uses it for "is this the active window" variables
    /// (#{window_active}, the `*` flag) so `display-message -t <win>` does
    /// not report every targeted window as active (issue #551) — the target
    /// is only *temporarily* focused to serve the request. None when no
    /// temporary focus is in effect.
    pub temp_focus_saved_active: Option<usize>,
    /// How many hook bodies are running. tmux runs a hook's commands with
    /// CMDQ_STATE_NOHOOKS, so a command among them fires no hooks (#964).
    pub hook_depth: usize,
    pub mode: Mode,
    /// Ids of panes in clock mode while another pane holds focus (#828).
    /// Clock mode belongs to one pane in tmux (`window_pane_set_mode`), but
    /// psmux keeps the live mode in `mode`, so the focused pane's clock is
    /// `Mode::ClockMode` and every other pane's is parked here, the same
    /// split `Pane::copy_state` gives copy mode.
    pub clock_panes: Vec<usize>,
    pub escape_time_ms: u64,
    pub repeat_time_ms: u64,
    /// True when prefix mode was re-armed by a repeatable binding (not initial prefix press).
    pub prefix_repeating: bool,
    /// None is tmux's KEYC_NONE: `set prefix None` turns the prefix off (#802).
    pub prefix_key: Option<(KeyCode, KeyModifiers)>,
    pub prefix2_key: Option<(KeyCode, KeyModifiers)>,
    pub prediction_dimming: bool,
    /// allow-predictions: when on, do not force PSReadLine PredictionSource to
    /// None after the profile loads, letting the user's own prediction settings
    /// take effect.  The pre-profile crash prevention (#109) still runs.
    /// Default: off
    pub allow_predictions: bool,
    pub drag: Option<DragState>,
    /// In-progress mouse drag on a floating pane's border (move/resize), if any.
    pub float_drag: Option<FloatDrag>,
    /// Most recently reported client viewport. New dynamic windows inherit it.
    pub client_area: Rect,
    pub last_window_area: Rect,
    pub mouse_enabled: bool,
    /// bold-is-bright: when on (default), rewrite crossterm's 256-indexed
    /// `38;5;N`/`48;5;N` (N<=15) back to the standard 30-37/90-97 SGR codes so
    /// the outer terminal applies "bold is bright" to the 16 basic colors
    /// (issue #425).  Turn off to pass crossterm's output through untouched,
    /// which keeps explicit 256-indexed low colors byte-accurate at the cost of
    /// losing bold-is-bright on basic colors.
    pub bold_is_bright: bool,
    /// sixel: when the client writes the sixel images panes emit to the outer
    /// terminal.  Server always parses and stores sixel images; this only
    /// gates the client-side emission (issue #431).
    pub sixel: SixelMode,
    /// Ids of sixel image blobs already shipped to attached clients this
    /// session.  The dump-state builder ships each blob's base64 bytes exactly
    /// once (in `image_blobs`) and records the id here; later frames carry only
    /// the tiny descriptor.  Cleared on client attach / refresh-client so a new
    /// (or re-attaching) client re-receives every currently-visible blob (M4).
    pub shipped_image_ids: std::collections::HashSet<u64>,
    /// Issue #473: the host terminal's colors as reported by the most recently
    /// attached client (or the PSMUX_HOST_COLORS override).  None until a
    /// client reports; the responder then falls back to the Campbell palette.
    pub host_colors: Option<HostColors>,
    /// scroll-enter-copy-mode: when off, mouse scroll at a shell prompt does NOT
    /// auto-enter copy mode.  Default: on (tmux parity).
    pub scroll_enter_copy_mode: bool,
    /// mouse-drag-enter-copy-mode: when on, dragging with the left button
    /// in a pane that does not track the mouse enters copy mode and selects
    /// there (tmux's MouseDragStart -> `copy-mode -M`) instead of painting
    /// the client-side selection overlay.  Default: off (keep the
    /// client-side selection, which copies on release).
    pub mouse_drag_enter_copy_mode: bool,
    /// ctrl-wheel-zoom: when on, a wheel notch with exactly Ctrl held in a
    /// client hosted by Windows Terminal is handed back to that terminal as
    /// its font zoom key instead of scrolling the pane.  psmux specific, no
    /// tmux equivalent.  Default: off.
    pub ctrl_wheel_zoom: bool,
    /// pwsh-mouse-selection: when on, client-side drag selection behaves like
    /// Windows 11 PowerShell — pane-aware clipping, no copy-on-release (copy
    /// only on right-click), word/line selection on double/triple-click.
    /// Default: off (preserves the legacy pwsh-style copy-on-release).
    pub pwsh_mouse_selection: bool,
    /// mouse-selection: when off, psmux disables its own client-side drag
    /// selection overlay so applications running inside a pane (opencode,
    /// nvim, etc.) can implement their own mouse selection without having
    /// psmux's selection rectangle drawn on top.  Mouse events are still
    /// forwarded to the application (click-to-focus, scroll, app-level
    /// mouse tracking continue to work).  Default: on.  (issue #245)
    pub mouse_selection: bool,
    /// mouse-selection-force: when on, psmux keeps client-side drag selection
    /// even when the pane application enabled mouse tracking. Plain clicks are
    /// deferred until release and replayed to the application; drags are
    /// consumed by psmux. Default: off.
    pub mouse_selection_force: bool,
    /// paste-detection: when on (default), Ctrl+V Press is suppressed and the
    /// Windows paste detection mechanism intercepts clipboard content injected
    /// by the console host.  When off, Ctrl+V is forwarded as send-key C-v so
    /// child applications (e.g. neovim visual block mode) can receive it.
    pub paste_detection: bool,
    /// choose-tree-preview: when on, choose-session and choose-tree pickers
    /// open with the live preview pane already visible (no need to press `p`).
    /// Default: off (matches tmux which has no preview-on-by-default option).
    pub choose_tree_preview: bool,
    /// Automatic paste buffers, newest first. Each keeps the name it was given
    /// when it was added (`paste_add`), so a newer buffer never renames an
    /// older one (issue #818).
    pub paste_buffers: Vec<PasteBuffer>,
    /// Named paste buffers (HashMap<name, content>). Named buffers are separate
    /// from the automatic stack and are made by `set-buffer -b name`.
    pub named_buffers: std::collections::HashMap<String, String>,
    /// The number the next automatic buffer is named with, `buffer<n>`. It only
    /// goes up (tmux's paste_next_index, paste.c:178).
    pub paste_next_index: u32,
    pub status_left: String,
    pub status_right: String,
    pub window_base_index: usize,
    /// True from the moment the server (or a warm claim) starts loading its
    /// startup config until the commands it kept have run. tmux runs the whole
    /// config before it makes the first window, so a `base-index` the config
    /// sets (a plugin's run-shell included) numbers that window. psmux makes
    /// the window first, so while this is set a base-index change moves the
    /// windows made so far with it (see `set_window_base_index`).
    pub startup_numbering: bool,
    /// Stable per-window display indices, parallel to `windows` and kept sorted
    /// ascending. `window_indices[i]` is the tmux-style number of `windows[i]`.
    /// Decoupling the display number from the Vec position lets `renumber-windows
    /// off` (the default) leave gaps when a window is killed, matching tmux.
    /// When this vec is out of sync with `windows` (e.g. mock AppState in unit
    /// tests that push windows directly), the helper methods fall back to the
    /// legacy affine mapping `pos + window_base_index`, so nothing breaks.
    pub window_indices: Vec<usize>,
    pub copy_anchor: Option<(u16,u16)>,
    /// Scroll offset when copy_anchor was set (for viewport-relative adjustment)
    pub copy_anchor_scroll_offset: usize,
    /// The view position that makes `copy_pos`'s screen row mean a specific
    /// CONTENT line, when that is not the position the view is parked on now.
    ///
    /// `None` is the ordinary case and it means "read this endpoint against the
    /// current offset".  Every route that moves the endpoint leaves it there,
    /// because it puts the endpoint on a row of the view the user is looking
    /// at: a cursor motion, `v` / `V` / `o`, a `send-keys -X` verb, a scroll.
    ///
    /// A mouse drag is the one exception, so it is the only thing that sets
    /// this.  Dragging on or past the pane's first or last row records the
    /// endpoint and THEN auto-scrolls the view (`scroll_copy_up` /
    /// `scroll_copy_down`), so for the rest of that gesture the endpoint's row
    /// belongs to the view it was measured in, not to the one now on screen.
    /// Reading it against the current offset put it on the wrong content line
    /// and the release yanked a different range than the client had painted.
    ///
    /// It used to be a plain `usize` that every endpoint write had to keep up
    /// to date.  Nine mouse handlers did and roughly ninety other call sites
    /// did not, so a keyboard selection made after scrolling resolved its
    /// endpoint against the live bottom of the buffer and copied a range
    /// displaced by the scroll offset.  `None` makes the common case correct
    /// by default and leaves the pin to the one gesture that needs it.
    pub copy_pos_scroll_offset: Option<usize>,
    pub copy_pos: Option<(u16,u16)>,
    /// Cell where mouse was pressed down in copy mode (for click vs drag detection, #199)
    pub copy_mouse_down_cell: Option<(u16,u16)>,
    /// The copy-mode endpoint of the last frame this server sent, i.e. the
    /// last cell it told a client to paint the selection at.
    ///
    /// Only the RAW mouse protocol reads this (`remote_mouse_up`): a client
    /// that forwards the terminal's reports verbatim cannot say what it
    /// painted, so a final motion that arrives together with the release — a
    /// slip while the button comes up, a phone's coarse last report, coalesced
    /// motion — is dropped by yanking to this instead of to `copy_pos`.  The
    /// semantic protocol (`pane-mouse`) does not need it: there the client
    /// re-reports the endpoint it actually painted just before the release
    /// (`copy_release_repin` in client.rs), which is the cell the user saw.
    /// `None` means no frame carried this gesture's selection, so the release
    /// falls back to `copy_pos`.
    pub copy_pos_published: Option<(u16,u16)>,
    pub copy_scroll_offset: usize,
    /// Selection mode: Char (default), Line (V), Rect (C-v)
    pub copy_selection_mode: SelectionMode,
    /// Copy-mode search query
    pub copy_search_query: String,    /// Numeric prefix count for copy-mode motions (vi-style)
    pub copy_count: Option<usize>,    /// Copy-mode search matches: (absolute_line, col_start, col_end).
    /// The line is an index into the whole pane buffer, scrollback history
    /// first and then the visible screen, so a match above the viewport is
    /// addressable (#612).
    pub copy_search_matches: Vec<(usize, u16, u16)>,
    /// Current match index in copy_search_matches
    pub copy_search_idx: usize,
    /// Search direction: true = forward (/), false = backward (?)
    pub copy_search_forward: bool,
    /// Pending find-char operation: (f=0,F=1,t=2,T=3) for next char input
    pub copy_find_char_pending: Option<u8>,
    /// Pending text-object prefix: 0 = 'a' (a-word), 1 = 'i' (inner-word)
    pub copy_text_object_pending: Option<u8>,
    /// Pending register selection: true when '"' was pressed, waiting for a-z
    pub copy_register_pending: bool,
    /// Currently selected named register (a-z), None = default unnamed
    pub copy_register: Option<char>,
    /// A paste of the OS clipboard (empty paste stack, #428) still waiting for
    /// a clipboard another window holds open.  The server loop holds every
    /// later request behind it so nothing overtakes the paste.
    pub clipboard_paste_pending: Option<crate::commands::PendingClipboardPaste>,
    /// Copy-mode mark set by `X` (set-mark): (scroll_offset, row, col).
    /// `M-x` (jump-to-mark) swaps the cursor with it, so pressing it twice
    /// returns you to where you started, same as tmux (#498).
    pub copy_mark: Option<(usize, u16, u16)>,
    /// Last f/F/t/T jump as (kind, char), so `;` (jump-again) and `,`
    /// (jump-reverse) can repeat it (#498).
    pub copy_last_jump: Option<(u8, char)>,
    /// tmux's `lastcx` and `lastsx`: the column a vertical move started from
    /// and the length of the line it was on, so up and down come back to the
    /// column, and a cursor at the end of its line stays at the end of each.
    pub copy_last_col: (u16, u16),
    /// Automatic refresh of the copy-mode snapshot from the live pane, tmux's
    /// `refresh-on` / `refresh-off` / `refresh-toggle` (window-copy.c
    /// `refresh_active`). Off by default. The one shot `refresh-from-pane`,
    /// which `r` runs, does not touch it (#498, discussion #694).
    pub copy_refresh_live: bool,
    /// The pane `data_version` the snapshot was last re-cloned at, so the
    /// automatic refresh only rebuilds it when the pane printed something.
    pub copy_refresh_version: u64,
    /// What C-w last cut at the server's fallback command prompt
    /// (`Mode::CommandPrompt`), for C-y to insert again. tmux keeps it as
    /// `prompt_saved` (status.c:1583) and drops it when the prompt closes
    /// (status.c:764), so it is cleared whenever that prompt opens. The other
    /// prompts keep their own in their `crate::prompt::Prompt`.
    pub prompt_saved: Option<String>,
    /// Earlier copy-mode searches, oldest first, for Up and Down in the search
    /// prompt (tmux's per type prompt history, prompt.c `prompt_up_history`).
    pub copy_search_history: Vec<String>,
    /// Earlier answers to the copy mode goto line prompt, oldest first, for Up
    /// and Down there. tmux's goto line prompt is a command prompt and walks
    /// the command history, which psmux keeps in the client, out of the
    /// server's reach; this prompt keeps a history of its own instead.
    pub copy_goto_history: Vec<String>,
    /// Whether the search matches are drawn highlighted. tmux keeps them
    /// (`searchmark`) from a search until a command marked CLEAR_ALWAYS runs,
    /// such as begin-selection, clear-selection, rectangle-toggle or set-mark
    /// (window-copy.c `window_copy_command`) (discussion #694).
    pub copy_search_marks: bool,
    /// When true the copy-mode position indicator is not drawn. Toggled by `P`
    /// (`toggle-position`) and set on entry by `copy-mode -H` (#704). It lives
    /// on the mode the way tmux's `hide_position` does, so leaving copy mode
    /// and coming back shows the indicator again.
    pub copy_hide_position: bool,
    /// tmux's `scroll_exit`: set when the mode is created by `copy-mode -e`
    /// (or later by `send -X scroll-exit-on`). While set, page-down,
    /// halfpage-down and scroll-down leave copy mode once the view is back at
    /// the bottom with no selection (window-copy.c window_copy_pagedown1 and
    /// window_copy_cmd_scroll_down, #1161).
    pub copy_scroll_exit: bool,
    /// Panes whose window name automatic-rename last took from a child
    /// program (#1162). When that child is gone the name goes back to the
    /// pane's own process, as tmux's `#{pane_current_command}` would; a
    /// window that never had a child name keeps its name (#229).
    pub auto_named_from_child: std::collections::HashSet<usize>,
    /// Panes whose last automatic-rename check read a process table from
    /// before their last output (#1192). The check is owed again, however it was
    /// dated for the throttle (`helpers::note_name_check_table`).
    pub name_check_stale: std::collections::HashSet<usize>,
    /// Set by a copy-mode command that changes only how the mode is drawn, with
    /// nothing in the pane or the layout to notice. The server loop turns it
    /// into one frame and clears it. tmux says the same thing by returning
    /// `WINDOW_COPY_CMD_REDRAW` from the command (#704).
    pub copy_needs_redraw: bool,
    /// Options a `set-option` on the server's own command path (a hook, a key
    /// binding, a menu, confirm-before) wrote in process. The value is already
    /// in place; the server loop runs what a client's set-option request runs
    /// after the write (warm pane, command-alias, pane-border-status, a fresh
    /// frame) and clears the list. The command used to send itself back to the
    /// server as well, so the write happened twice: `set -ga` appended twice
    /// and a bare `set -g mouse` toggled straight back.
    pub in_process_option_writes: Vec<String>,
    /// Named registers a-z for copy-mode yank/paste
    pub named_registers: std::collections::HashMap<char, String>,
    pub display_map: Vec<(usize, Vec<usize>)>,
    /// Key tables: "prefix" (default), "root", "copy-mode-vi", "copy-mode-emacs", etc.
    pub key_tables: std::collections::HashMap<String, Vec<Bind>>,
    /// Current key table for switch-client -T (None = normal mode)
    pub current_key_table: Option<String>,
    pub control_rx: Option<mpsc::Receiver<CtrlReq>>,
    /// Sender for the same channel `control_rx` receives on, so code already
    /// running ON the server loop can queue follow-up work for a later
    /// iteration instead of recursing.
    ///
    /// Used by the copy-mode key tables: a `bind -T copy-mode-vi y send-keys -X
    /// copy-pipe-and-cancel "clip.exe"` resolves while handling a keystroke, and
    /// the `send-keys -X` implementation lives in the loop's own
    /// `CtrlReq::SendKeysX` arm. Re-entering it directly is not possible, and
    /// routing back out through `execute_command_string` would make the server
    /// open a TCP connection to itself while the loop is blocked doing so —
    /// a deadlock. Queueing costs one loop iteration and cannot deadlock.
    pub control_tx: Option<mpsc::Sender<CtrlReq>>,
    pub control_port: Option<u16>,
    pub session_key: String,
    /// Receiver for async run-shell results (title, output).
    /// Commands are spawned in background threads and results polled each frame.
    pub run_shell_rx: Option<mpsc::Receiver<(String, String)>>,
    /// Sender cloned into each run-shell background thread.
    pub run_shell_tx: Option<mpsc::Sender<(String, String)>>,
    /// Receiver for async #(command) format-job results (cmd, output).
    /// Preinitialized in the server loop (unlike run_shell_*) because
    /// run_shell_command sees only &AppState and can't create it lazily.
    pub format_job_rx: Option<mpsc::Receiver<(String, String)>>,
    /// Sender cloned into each #() background worker.
    pub format_job_tx: Option<mpsc::Sender<(String, String)>>,
    pub session_name: String,
    /// Numeric session ID (tmux-compatible: $0, $1, $2...).
    pub session_id: usize,
    /// -L socket name for namespace isolation (tmux compatible).
    /// When set, port/key files are stored as `{socket_name}__{session_name}.port`.
    pub socket_name: Option<String>,
    pub attached_clients: usize,
    /// Per-client terminal sizes for multi-client resize tracking.
    pub client_sizes: std::collections::HashMap<u64, (u16, u16)>,
    /// The most recently active client ID (for window_size="latest").
    pub latest_client_id: Option<u64>,
    /// Most recent client that explicitly reported a viewport size.
    pub latest_size_client_id: Option<u64>,
    /// Client registry: all active PERSISTENT and CONTROL clients.
    pub client_registry: std::collections::HashMap<u64, ClientInfo>,
    /// A `command-prompt` run from the command line, waiting for the client it
    /// targets to open it (#789 follow up). It rides in every state frame until
    /// that client reports the prompt closed with `prompt-done <id>`.
    pub prompt_request: Option<PromptRequest>,
    /// The id the next prompt request gets.
    pub prompt_request_seq: u64,
    /// The command lines waiting for their prompt (no `-b`), by request id:
    /// each gets its reply when the prompt closes, as tmux's client waits.
    pub prompt_waiters: Vec<(u64, std::sync::mpsc::Sender<String>)>,
    /// The command lines waiting for the popup they opened to go away, by
    /// that popup's serial. Each gets the exit status of the popup's command,
    /// as tmux's client waits (cmd-display-menu.c returns CMD_RETURN_WAIT and
    /// popup_free_cb hands the status to the client).
    pub popup_waiters: Vec<(u64, std::sync::mpsc::Sender<String>)>,
    /// Counts the display-popup popups opened, so a waiter can tell its own
    /// popup from one opened over it.
    pub popup_serial: u64,
    /// The exit status of the open popup's command, once it has exited.
    pub popup_exit: Option<u32>,
    pub created_at: jiff::ZonedDateTime,
    pub next_win_id: usize,
    pub next_pane_id: usize,
    /// Pane ids already auto-healed once by `@heal-crashed-panes`. A pane is
    /// respawned at most once so a shell that crashes on every startup can't
    /// spin an infinite respawn loop; after one heal it falls through to the
    /// normal reap path.
    pub healed_pane_ids: std::collections::HashSet<usize>,
    /// Whether the attached client is currently in prefix mode (for `client_prefix` format var).
    pub client_prefix_active: bool,
    pub sync_input: bool,
    /// Hooks: map of hook name to list of commands
    pub hooks: std::collections::HashMap<String, Vec<String>>,
    /// Wait-for channels: map of channel name to list of waiting senders
    pub wait_channels: std::collections::HashMap<String, WaitChannel>,
    /// Pipe pane processes
    pub pipe_panes: Vec<PipePaneState>,
    /// Vec position of the last window (last-window, `!`, the `-` flag).
    /// [`NO_LAST_WINDOW`] until a window has been left: a fresh session has
    /// none, and tmux reports none (#601 follow up). Read it through
    /// [`AppState::last_window_pos`], which also refuses the current window.
    pub last_window_idx: usize,
    /// Last active pane path (for last-pane command)
    pub last_pane_path: Vec<usize>,
    /// history-limit: scrollback buffer size (default 2000)
    pub history_limit: usize,
    /// display-time: how long messages are shown (ms, default 750)
    pub display_time_ms: u64,
    /// display-panes-time: how long pane overlay is shown (ms, default 1000)
    pub display_panes_time_ms: u64,
    /// pane-base-index: first pane id (default 0)
    pub pane_base_index: usize,
    /// focus-events: pass focus events to apps
    pub focus_events: bool,
    /// mode-keys: vi or emacs (stored for compat, default emacs)
    pub mode_keys: String,
    /// status: whether status bar is shown
    pub status_visible: bool,
    /// status-position: "top" or "bottom" (default "bottom")
    pub status_position: String,
    /// priority: scheduling class for psmux's OWN processes, never for pane
    /// children (issue #608). One of "normal", "above-normal", "high".
    pub priority: String,
    /// status-style: stored for compat
    pub status_style: String,
    /// status-bg and status-fg: tmux's colour options, in the form show prints
    /// them (`default` until set), laid over status-style when the status line
    /// is drawn (helpers::status_line_style).
    pub status_bg: String,
    pub status_fg: String,
    /// default-command / default-shell: shell to launch for new panes
    pub default_shell: String,
    /// word-separators: characters that delimit words in copy mode
    pub word_separators: String,
    /// renumber-windows: auto-renumber on close
    pub renumber_windows: bool,
    /// automatic-rename: update window name from active pane's running command
    pub automatic_rename: bool,
    /// allow-rename: allow programs to set window title via escape sequences
    pub allow_rename: bool,
    /// allow-set-title: allow programs to set pane title via OSC 0/2 escape sequences
    pub allow_set_title: bool,
    /// program-status: accept OSC 7501 reports and answer its capability
    /// query. Off by default; mirrored into `PROGRAM_STATUS_ENABLED`.
    pub program_status: bool,
    /// monitor-activity / visual-activity: stored for compat
    pub monitor_activity: bool,
    pub visual_activity: bool,
    /// activity-action: what to do on activity ("any", "none", "current", "other")
    pub activity_action: String,
    /// silence-action: what to do on silence ("any", "none", "current", "other")
    pub silence_action: String,
    /// remain-on-exit: whether a pane stays after its program exits
    /// (off, on, failed, key or failed-key), the global value windows and
    /// panes inherit.
    pub remain_on_exit: RemainOnExit,
    /// destroy-unattached: exit server when no clients remain attached
    pub destroy_unattached: bool,
    /// exit-empty: exit server when all panes/windows are empty
    pub exit_empty: bool,
    /// aggressive-resize: resize window to smallest attached client
    pub aggressive_resize: bool,
    /// set-titles: update terminal title
    pub set_titles: bool,
    /// set-titles-string: format for terminal title
    pub set_titles_string: String,
    /// update-environment: an ARRAY option (crate::option_array), the fnmatch
    /// patterns of the client variables copied into the session environment
    /// on attach and at new-session (environ.c:186, environ_update), used in
    /// key order.
    pub update_environment: crate::option_array::OptionArray,
    /// user-keys: server-scope ARRAY, element N the byte sequence of the key
    /// UserN (crate::user_keys). The clients match the sequences on the VT and
    /// pipe input routes; the render options carry them.
    pub user_keys: crate::option_array::OptionArray,
    /// Environment variables set via set-environment
    pub environment: std::collections::HashMap<String, String>,
    /// Removal markers, hidden entries and shadowed global values that
    /// `environment` cannot express (tmux global vs session scopes, #775).
    pub env_scopes: crate::environ::EnvScopes,
    /// Built in options kept as the text they were set to (`status-keys`,
    /// `popup-style`, `window-style`, ...), for lack of a typed field, and the
    /// names tmux's table knows that psmux has no setter for (#846). Kept out
    /// of `environment`, which every child pane gets as variables (#105,
    /// #137). No `@name` lives here.
    pub builtin_text_options: std::collections::HashMap<String, String>,
    /// User options (`@name`), one table per scope as in tmux (#1153): the
    /// server's (`set -s @name`, tmux `global_options`), which has no parent
    /// and which `#{@name}` reads before any other. All of these are kept out
    /// of `environment`, which every child pane gets as variables (#105).
    pub server_user_options: std::collections::HashMap<String, String>,
    /// User options in the GLOBAL session table (`set -g @name`, tmux
    /// `global_s_options`), the parent of the session's own.
    pub global_session_user_options: std::collections::HashMap<String, String>,
    /// The session's own user options (`set @name`, tmux `s->options`).
    /// `set -u @name` removes the entry, so the global value shows again.
    pub session_user_options: std::collections::HashMap<String, String>,
    /// User options in tmux's GLOBAL window table (`set -gw @name`), which
    /// every window inherits from before the session chain is consulted
    /// (format.c format_find). A window's own `@name` lives in
    /// `Window::window_options`.
    pub global_window_user_options: std::collections::HashMap<String, String>,
    /// Tracks which options have been explicitly set by the user or config.
    /// Used by set-option -o (only-if-unset) to distinguish defaults from
    /// explicitly configured values.
    pub user_set_options: std::collections::HashSet<String>,
    /// The session's own option table (#803), kept as the GLOBAL values it
    /// shadows. psmux runs one session per server, so the typed fields above
    /// already hold what the session uses: its own value when it set one, the
    /// global otherwise, which is tmux's options_get walk from the session
    /// table to its parent. An entry here means "this session overrides
    /// `name`" and holds what `show -g` reports and `set -u` falls back to:
    /// `Some(value)` for a global somebody set, `None` for the built in
    /// default. See options::apply_set_session_option.
    pub session_option_globals: std::collections::HashMap<String, Option<String>>,
    /// The global ARRAY a session array option shadows, kept whole so its keys
    /// survive (#803 for an array, update-environment). The typed array holds
    /// the session's own elements, which start empty as tmux's session table
    /// does; `session_option_globals` still marks the override.
    pub session_array_globals: std::collections::HashMap<String, crate::option_array::OptionArray>,
    /// pane-border-style: style for inactive pane borders
    pub pane_border_style: String,
    /// pane-active-border-style: style for active pane borders
    pub pane_active_border_style: String,
    /// pane-border-hover-style: style for border hover highlight
    pub pane_border_hover_style: String,
    /// window-status-format: format for inactive window tabs
    pub window_status_format: String,
    /// window-status-current-format: format for active window tab
    pub window_status_current_format: String,
    /// window-status-separator: between window status entries
    pub window_status_separator: String,
    /// window-status-style: style for inactive window status
    pub window_status_style: String,
    /// window-status-current-style: style for active window status
    pub window_status_current_style: String,
    /// window-status-activity-style: style for windows with activity
    pub window_status_activity_style: String,
    /// window-status-bell-style: style for windows with bell
    pub window_status_bell_style: String,
    /// window-status-last-style: style for last active window
    pub window_status_last_style: String,
    /// message-style: style for status-line messages
    pub message_style: String,
    /// message-command-style: style for command prompt
    pub message_command_style: String,
    /// mode-style: style for copy-mode highlighting
    pub mode_style: String,
    /// status-left-style: style for status-left area
    pub status_left_style: String,
    /// status-right-style: style for status-right area
    pub status_right_style: String,
    /// Marked pane: (window_index, pane_id) — set by select-pane -m
    pub marked_pane: Option<(usize, usize)>,
    /// monitor-silence: seconds of silence before flagging (0 = off)
    pub monitor_silence: u64,
    /// bell-action: "any", "none", "current", "other"
    pub bell_action: String,
    /// visual-bell: show visual indicator on bell
    pub visual_bell: bool,
    /// Command prompt history
    pub command_history: Vec<String>,
    /// Command prompt history index (for up/down navigation)
    pub command_history_idx: usize,
    /// Whether the command prompt vi mode is in normal (true) vs insert (false)
    pub command_vi_normal: bool,
    /// status-interval: seconds between status-line refreshes (default 15)
    pub status_interval: u64,
    /// Last time the status-interval hook was fired
    pub last_status_interval_fire: std::time::Instant,
    /// TTL cache for `#(cmd)` shell expansions. Without this the format
    /// engine spawns a fresh subprocess on every state_dirty push (~30/s
    /// during active typing), which serializes a slow helper (e.g. pwsh
    /// at ~280 ms cold-start) onto the server main loop and lags echo.
    /// Keyed by command string; entries expire after `status_interval`.
    pub format_shell_cache: std::sync::Mutex<std::collections::HashMap<String, ShellEntry>>,
    /// status-justify: left, centre, right, absolute-centre
    pub status_justify: String,
    /// main-pane-width as written: cells or `N%` of the window less the
    /// border (tmux options-table.c default "80", layout_set_main_v).
    pub main_pane_width: String,
    /// main-pane-height as written: cells or `N%` (tmux default "24",
    /// layout_set_main_h).
    pub main_pane_height: String,
    /// status-left-length: max display width for status-left (default 10)
    pub status_left_length: usize,
    /// status-right-length: max display width for status-right (default 40)
    pub status_right_length: usize,
    /// status lines: number of status bar lines (default 1, set via `set status N`)
    pub status_lines: usize,
    /// status-format: an ARRAY option (crate::option_array), one format per
    /// status line by index; `status-format[0]`, when set, replaces the
    /// default status-left, window list and status-right layout of line 0.
    pub status_format: crate::option_array::OptionArray,
    /// pane-colours (#980): the global window array and every window's and
    /// pane's own table.
    pub pane_colours: crate::pane_colours::PaneColours,
    /// What crate::scroll_on_clear has pushed into the panes.
    pub scroll_on_clear: crate::scroll_on_clear::ScrollOnClear,
    /// What crate::cursor_colour has pushed into the panes.
    pub cursor_colour: crate::cursor_colour::CursorColourOption,
    /// What crate::style_colours has pushed into the panes.
    pub style_colours: crate::style_colours::StyleColours,
    /// The crate::pane_theme counter as its last look at the panes found it.
    pub theme_moves_seen: u64,
    /// Set once a pane or window holds a drawing option of its own
    /// (`set -p` / `set -w` window-style, pane-border-style, ...; #1175), so
    /// frames and the colour pass look for per pane values. See
    /// crate::pane_style.
    pub pane_style_local: bool,
    /// window-size: "smallest", "largest", "manual", "latest" (default "latest")
    pub window_size: String,
    /// `default-size` (session option): the size of a session and of a new
    /// window that no client sizes, and of every new window under
    /// `window-size manual` (resize_window::new_window_area).
    pub default_size: String,
    /// Requested manual geometry, keyed by window ID. The visible geometry may
    /// be smaller while a control client has a per-window size constraint.
    pub manual_window_sizes: std::collections::HashMap<usize, (u16, u16)>,
    /// allow-passthrough: "on", "off", "all" (default "off")
    pub allow_passthrough: String,
    pub host_events: crate::frame_oneshot::OneShots,
    /// copy-command: command to pipe yanked text to (default empty)
    pub copy_command: String,
    /// command-alias: the server ARRAY option, shared with the connection
    /// threads, which expand aliases without a round trip to the main loop.
    /// Written in place, never replaced, so every holder sees the change.
    pub command_aliases: crate::command_alias::SharedAliases,
    /// codepoint-widths: server-scope ARRAY of Unicode width overrides by
    /// index (crate::option_array), applied in index order so a later element
    /// wins. Stored as the entry strings so `show-options` can echo them
    /// back; the parsed lookup table lives in the vt100 crate, which is where
    /// every width decision is made.
    pub codepoint_widths: crate::option_array::OptionArray,
    /// terminal-features: server-scope ARRAY of `pattern:feature:...`
    /// entries, starting as tmux 3.8's default (crate::option_array). Kept
    /// for set, show and `#{}` only; nothing reads it, as the client's
    /// features come from its own report at attach (#763).
    pub terminal_features: crate::option_array::OptionArray,
    /// terminal-overrides: server-scope ARRAY of `pattern:cap...` entries by
    /// index, starting as tmux's default `linux*:AX@` (crate::option_array).
    /// The attach client honours smcup/rmcup from it (issue #700, see
    /// crate::terminal_overrides).
    pub terminal_overrides: crate::option_array::OptionArray,
    /// Config parse warnings (unknown command/option, malformed value, missing
    /// args) collected during a config load or source-file, surfaced to the
    /// user instead of being silently ignored (issue #370 follow-up).
    pub config_warnings: Vec<String>,
    /// Source jobs (issue #842) that have not reported yet. While one runs, a
    /// new source adds its warnings to `config_warnings` instead of starting
    /// the list over, and a job that finishes adds its own, so two sources
    /// that overlap both stay in the list and in config-warnings.log.
    pub source_jobs_running: usize,
    /// 1-based line number currently being parsed, used to prefix warnings as
    /// `file:line: message` (file comes from config::current_config_file()).
    /// None when parsing a single runtime command.
    pub config_warn_line: Option<usize>,
    /// Set while a runtime source-file or the startup config is parsed
    /// (config::source_runtime, config::load_config): from the file's first
    /// command on, its lines are kept here in order for the source job instead
    /// of being applied or dropped (issue #842). None for every other parse.
    pub source_defer: Option<SourceDefer>,
    /// The lines the startup config kept for its source job: load_config
    /// fills it, and the server starts the job once its loop can answer the
    /// job's requests (start_startup_config_job).
    pub startup_source_lines: Vec<DeferredConfigLine>,
    /// This server is a session that a config file's `new-session` made
    /// (CONFIG_SESSION_ENV). tmux runs its config once, in the server that
    /// session shares, so its startup job runs only the commands whose effect
    /// is server wide there (config::made_session_runs). Without it a config
    /// with `new-session -d` would start servers without end.
    pub config_made_session: bool,
    /// Set by `claim-prepare` (#1147): this standby has already adopted the
    /// environment and loaded the config that a claim would, before a
    /// `start-server` command list ran on it. Holds what the claim needs
    /// from that step: the spawn inputs the standby booted with, and whether
    /// the adopted environment changed anything / PATH.
    pub claim_prepared: Option<((String, bool, bool, bool, bool), bool, bool)>,
    /// set-clipboard: "on", "off", "external" (default "external", as tmux)
    pub set_clipboard: String,
    /// One-shot clipboard text to be sent to the client via OSC 52 (set by yank, consumed by dump-state).
    pub clipboard_osc52: Option<String>,
    /// One-shot bell forward flag: set when an audible bell should be emitted on the client terminal.
    pub bell_forward: bool,
    /// env-shim: inject a Unix-compatible `env` function into PowerShell panes
    /// so that `env VAR=val command` syntax works (required by Claude Code, etc.).
    /// Default: on
    pub env_shim: bool,
    /// claude-code-fix-tty: inject a Node.js preload script via NODE_OPTIONS
    /// that patches process.stdout.isTTY = true inside ConPTY panes.  Works around
    /// Claude Code's isTTY gate that forces in-process agent mode on Windows
    /// (claude-code#26244).  Once Claude Code fixes the bug upstream, users can
    /// disable this with: set -g claude-code-fix-tty off
    /// Default: on
    pub claude_code_fix_tty: bool,
    /// claude-code-force-interactive: set CLAUDE_CODE_FORCE_INTERACTIVE=1 in
    /// pane environments so Claude Code treats the session as interactive even
    /// when its own heuristics disagree.  This prevents the non-interactive
    /// fast-path that bypasses teammateMode entirely.
    /// Once Claude Code fixes the bug upstream, disable with:
    ///   set -g claude-code-force-interactive off
    /// Default: on
    pub claude_code_force_interactive: bool,
    /// Last mouse hover position (col, row) for same-coordinate deduplication.
    /// Windows Terminal suppresses consecutive MOUSE_MOVED at the same position.
    pub last_hover_pos: Option<(u16, u16)>,
    /// The mouse event the running mouse binding was looked up for, read by
    /// #{mouse_x}, #{mouse_y}, #{mouse_line}, #{mouse_word},
    /// #{mouse_status_line} and #{mouse_status_range} (#988).
    pub mouse_fmt: Option<MouseFormat>,
    /// Transient status-bar message from display-message (without -p).
    /// Tuple of (message_text, timestamp_when_set, optional per_message_duration_ms).
    pub status_message: Option<(String, std::time::Instant, Option<u64>)>,
    /// The timestamp of a `display-message -N` status message: key presses
    /// leave THAT message up until its delay expires (cmd-display-message.c
    /// Nflag -> status_message_set ignore_keys). Compared against the
    /// message's own Instant so any later message is not affected.
    pub status_message_ignore_keys: Option<std::time::Instant>,
    /// Whether warm pane/server pre-spawning is enabled (default: on).
    /// When off, new sessions/windows always cold-spawn a fresh shell.
    pub warm_enabled: bool,
    /// Whether DEC private modes 47 / 1049 (alternate screen) are honoured
    /// for new panes (default: on).  When off, full-screen TUI apps that
    /// would normally enter the alt screen instead write straight to the
    /// main grid, so their output ends up in scrollback and is reachable
    /// by `capture-pane -S` and copy-mode (psmux issue #88).  Mirrors
    /// tmux's `set -g alternate-screen on/off`.
    pub allow_alternate_screen: bool,
    /// Pool of pre spawned spare shells, ready for an instant new-window or
    /// split. Depth comes from the `warm-pool-size` option; see [`WarmPool`].
    pub warm_pane: WarmPool,
    /// Startup hold on background shell spawns, see [`BootHold`]. `Some` only
    /// from the first window's creation until its shell has started.
    pub boot_hold: Option<BootHold>,
    /// After the boot hold releases, the pool starts one spare at a time
    /// until one is ready or somebody claims. See [`BootHold`].
    pub pool_trickle: bool,
    /// Where a finished background spare is posted back to the server loop.
    /// Held here rather than only in `run_server` so a claim can schedule its
    /// own refill the moment it happens: the claim that misses goes on to cold
    /// spawn, which blocks the loop for a whole shell startup, and a refill
    /// scheduled after that is a refill scheduled far too late.
    pub warm_refill_tx: Option<std::sync::mpsc::Sender<Option<WarmPane>>>,
    /// The matching receiver, so a claim that found nothing can wait for a spare
    /// that is already on its way instead of spawning a further shell. Taken out
    /// and put back around each use, as `control_rx` is.
    pub warm_refill_rx: Option<std::sync::mpsc::Receiver<Option<WarmPane>>>,
    /// Plugin .ps1 scripts queued during config loading for post-startup execution.
    /// These need the server to be running (TCP listener) before they can apply.
    /// run_server starts them after the startup load, and a warm claim after
    /// its reply; a config line the server parses later (a source job's
    /// replay, a runtime source) starts those it queues at once
    /// (server::spawn_plugin_scripts).
    pub pending_plugin_scripts: Vec<String>,
    /// The config declared ppm (`set -g @plugin '.../ppm'`). ppm runs the
    /// entry script of each declared plugin that has no plugin.conf, so psmux
    /// then leaves those scripts to it. Cleared by each load_config.
    pub ppm_declared: bool,
    /// Connected control mode clients (keyed by client_id).
    pub control_clients: HashMap<u64, ControlClient>,
    /// Clients that set `refresh-client -f ignore-size` (tmux
    /// CLIENT_IGNORESIZE): left out of the window size while any attached
    /// client has not set it (resize.c ignore_client_size, #825).
    pub ignore_size_clients: HashSet<u64>,
    /// The window list as control clients were last told about it
    /// (control::sync_window_changes), so any change, whatever made it, is
    /// announced once (#811).
    pub control_windows_seen: Option<crate::control::WindowSnapshot>,
    /// Session group name (set by `new-session -t target` for tmux group semantics).
    /// Sessions in the same group logically share a window list.
    pub session_group: Option<String>,
    /// When true, hardcoded default keybindings are suppressed (set by unbind-key -a).
    pub defaults_suppressed: bool,
    /// Built-in copy-mode keys the user took away with `unbind -T copy-mode-vi
    /// <key>` (or `-T copy-mode`, or `unbind -a -T` on either table), keyed by
    /// table name and normalised key. tmux holds its copy-mode defaults in real
    /// key tables, so unbinding one leaves the key doing nothing; psmux's
    /// built-in handlers consult this set to do the same, and `list-keys` leaves
    /// these keys out. Cleared whenever the default bindings are re-seeded.
    pub copy_mode_defaults_unbound: std::collections::HashSet<(String, (KeyCode, KeyModifiers))>,
    /// The mouse event a user mouse binding is running for, so `send-keys -M`
    /// in that binding can hand it to the pane: (pane id, SGR button with
    /// modifier bits, press, pointer cell, when).
    pub last_mouse_event: Option<(usize, u8, bool, Option<(i16, i16)>, std::time::Instant)>,
    /// The config file the server loaded at startup (the -f /
    /// PSMUX_CONFIG_FILE override or the first default path that existed).
    /// A runtime source-file of THIS file is a config reload and starts from
    /// the default bindings; any other file only adds, as in tmux.
    pub startup_config_file: Option<String>,
    /// tmux's click timer (server-client.c click_timer): the pane, the cell
    /// of the last left press in it, how many presses so far (1 or 2) and
    /// when the timer runs out. A second press inside the window is
    /// SecondClick1Pane; a third is TripleClick1Pane; the timer running out
    /// after a second press is DoubleClick1Pane.
    pub click_state: Option<(usize, (i16, i16), u8, std::time::Instant)>,
    /// When the built-in double / triple click finishes (tmux's
    /// `run -d0.3 ; send -X copy-pipe-and-cancel`): copy and leave copy mode.
    pub click_finish_at: Option<std::time::Instant>,
    /// Panes extracted for cross-session forwarding, keyed by forward_id.
    /// The source server keeps these alive so the real ConPTY continues running.
    pub forwarded_panes: HashMap<u64, ForwardedPane>,
    /// Counter for generating unique forward IDs.
    pub next_forward_id: u64,
}

/// What a tmux window target spec resolved to, the output of
/// [`AppState::resolve_window_spec`].
///
/// The two cases are tmux's: an existing window, or (only where tmux sets
/// `CMD_FIND_WINDOW_INDEX`, i.e. move-window/link-window `-t`) a destination
/// number that no window holds yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowTarget {
    /// Vec position of an existing window.
    Pos(usize),
    /// A display index that currently holds no window.
    FreeIndex(usize),
}

impl WindowTarget {
    /// Vec position of the existing window, or None for a free index.
    pub fn pos(self) -> Option<usize> {
        match self { WindowTarget::Pos(p) => Some(p), WindowTarget::FreeIndex(_) => None }
    }
}

/// Where a `new-window` goes: its raw `-t` and the flags that decide the
/// index (tmux cmd-new-window.c, flag set `abc:de:EF:kn:PSt:T:`).
///
/// tmux resolves the `-t` with `CMD_FIND_WINDOW_INDEX`, so `sess:N` naming no
/// window is the index the new window takes. psmux used to validate that `-t`
/// as an EXISTING window and dropped the command at exit 0 when none held N,
/// and the server always appended, so `-t sess:N`, `-a`, `-b`, `-k` and `-S`
/// all did nothing tmux does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewWindowPlacement {
    /// The raw `-t` value (`sess:N`, `:N`, `N`, `sess`, `sess:name`, ...).
    pub target: Option<String>,
    /// `-a`: insert after the target window, shuffling the ones above up.
    pub after: bool,
    /// `-b`: insert before the target window, shuffling it and those above up.
    pub before: bool,
    /// `-k`: an index already in use is replaced rather than refused.
    pub kill: bool,
    /// `-S`: with `-n` and no index, select the window of that name if any.
    pub select_existing: bool,
}

impl NewWindowPlacement {
    /// Read the placement flags out of a new-window argument list. `-t` is
    /// taken from `outer_target` when the route already peeled it off.
    pub fn from_args(args: &[&str], outer_target: Option<&str>) -> Self {
        let mut p = NewWindowPlacement { target: outer_target.map(|t| t.to_string()), ..Default::default() };
        let mut i = 0;
        while i < args.len() {
            let a = args[i];
            if a == "--" { break; }
            // Value taking flags: skip the value so it is never read as a flag.
            if matches!(a, "-c" | "-e" | "-F" | "-n" | "-T") { i += 2; continue; }
            if a == "-t" {
                if let Some(v) = args.get(i + 1) { p.target = Some(v.trim_matches('"').to_string()); }
                i += 2;
                continue;
            }
            if a.len() > 1 && a.starts_with('-') && a[1..].chars().all(|c| c.is_ascii_alphabetic()) {
                for c in a[1..].chars() {
                    match c {
                        'a' => p.after = true,
                        'b' => p.before = true,
                        'k' => p.kill = true,
                        'S' => p.select_existing = true,
                        _ => {}
                    }
                    // A value flag inside a cluster ends it (its value follows).
                    if matches!(c, 'c' | 'e' | 'F' | 'n' | 'T' | 't') { break; }
                }
            } else if !a.starts_with('-') {
                // First positional: the shell command, nothing after it is a flag.
                break;
            }
            i += 1;
        }
        p
    }
}

/// What a `new-window` resolved to before anything is spawned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewWindowPlan {
    /// `-S -n name` found that window: select it (None with `-d`).
    SelectExisting(Option<usize>),
    /// Spawn a window. `index` is its display index (None: the next free one),
    /// `kill_pos` the Vec position of the window `-k` replaces.
    Create { index: Option<usize>, kill_pos: Option<usize> },
}

/// An automatic paste buffer and the name it got when it was added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasteBuffer {
    pub name: String,
    pub data: String,
}

impl PartialEq<&str> for PasteBuffer {
    fn eq(&self, other: &&str) -> bool { self.data == *other }
}

impl PartialEq<str> for PasteBuffer {
    fn eq(&self, other: &str) -> bool { self.data == other }
}

impl PartialEq<String> for PasteBuffer {
    fn eq(&self, other: &String) -> bool { &self.data == other }
}

/// How many automatic buffers are kept; the oldest goes first.
pub const PASTE_BUFFER_LIMIT: usize = 10;

impl AppState {
    /// Whether a buffer of this name exists, automatic or named.
    pub fn paste_name_in_use(&self, name: &str) -> bool {
        self.named_buffers.contains_key(name) || self.paste_buffers.iter().any(|b| b.name == name)
    }

    /// Add an automatic buffer, as tmux's paste_add does (paste.c:160 to
    /// :208): empty data adds nothing, the oldest automatic buffer goes when
    /// the limit is reached, and the new one is named `buffer<n>` from a
    /// counter that only goes up, skipping any name in use.
    pub fn paste_add(&mut self, data: String) {
        if data.is_empty() {
            return;
        }
        while self.paste_buffers.len() >= PASTE_BUFFER_LIMIT {
            if let Some(old) = self.paste_buffers.pop() {
                self.paste_notify(false, old.name);
            }
        }
        let name = loop {
            let n = format!("buffer{}", self.paste_next_index);
            self.paste_next_index = self.paste_next_index.wrapping_add(1);
            if !self.paste_name_in_use(&n) {
                break n;
            }
        };
        self.paste_buffers.insert(0, PasteBuffer { name: name.clone(), data });
        self.paste_notify(true, name);
    }

    /// Tell control clients a buffer changed or went away, as paste.c's
    /// paste_fire_event does for every add, set, rename and free (#813).
    fn paste_notify(&self, changed: bool, name: String) {
        if self.control_clients.is_empty() {
            return;
        }
        let notif = if changed {
            ControlNotification::PasteBufferChanged { name }
        } else {
            ControlNotification::PasteBufferDeleted { name }
        };
        crate::control::emit_notification(self, notif);
    }

    /// Tests: make the automatic buffers exactly these, newest first, named as
    /// if they had been added one by one from the oldest.
    #[cfg(test)]
    pub fn paste_set_stack(&mut self, newest_first: &[&str]) {
        self.paste_buffers.clear();
        for d in newest_first.iter().rev() {
            self.paste_add(d.to_string());
        }
    }

    /// The newest automatic buffer's data (tmux's paste_get_top, which skips
    /// named buffers, paste.c:107).
    pub fn paste_top(&self) -> Option<&str> {
        self.paste_buffers.first().map(|b| b.data.as_str())
    }

    /// A buffer's data by name, automatic or named (tmux's paste_get_name,
    /// paste.c:124).
    pub fn paste_get(&self, name: &str) -> Option<&str> {
        if let Some(b) = self.paste_buffers.iter().find(|b| b.name == name) {
            return Some(b.data.as_str());
        }
        self.named_buffers.get(name).map(String::as_str)
    }

    /// Store `data` under `name`, replacing any buffer of that name, automatic
    /// or named, as tmux's paste_set does (paste.c:269 to :316). Empty data
    /// changes nothing.
    pub fn paste_set(&mut self, name: &str, data: String) {
        if data.is_empty() {
            return;
        }
        // paste_set frees a buffer of the same name first (paste.c:293).
        let before = self.paste_buffers.len();
        self.paste_buffers.retain(|b| b.name != name);
        let replaced = self.paste_buffers.len() != before;
        if self.named_buffers.insert(name.to_string(), data).is_some() || replaced {
            self.paste_notify(false, name.to_string());
        }
        self.paste_notify(true, name.to_string());
    }

    /// Delete the buffer of this name. False when there is none.
    pub fn paste_delete(&mut self, name: &str) -> bool {
        let found = if let Some(i) = self.paste_buffers.iter().position(|b| b.name == name) {
            self.paste_buffers.remove(i);
            true
        } else {
            self.named_buffers.remove(name).is_some()
        };
        if found {
            self.paste_notify(false, name.to_string());
        }
        found
    }

    /// Every buffer as list-buffers prints it, `name: size bytes: "sample"`,
    /// the automatic ones newest first and then the named ones by name.
    /// `escape` writes line breaks in the sample as `\n`, for the chooser,
    /// which reads one buffer per line.
    pub fn paste_listing(&self, escape: bool) -> String {
        let line = |name: &str, data: &str| {
            let preview: String = data.chars().take(50).collect();
            let preview = if escape { preview.replace('\n', "\\n").replace('\r', "") } else { preview };
            format!("{}: {} bytes: \"{}\"\n", name, data.len(), preview)
        };
        let mut output = String::new();
        for b in &self.paste_buffers {
            output.push_str(&line(&b.name, &b.data));
        }
        let mut names: Vec<&String> = self.named_buffers.keys().collect();
        names.sort();
        for name in names {
            output.push_str(&line(name, &self.named_buffers[name]));
        }
        output
    }

    /// After a copy made a new top buffer, append it to the buffer that was on
    /// top before (`prev`, its name) instead of keeping both, as tmux's
    /// append-selection does: it adds the selection to the top buffer
    /// (window_copy_append_selection). Nothing happens if the copy added no
    /// buffer or there was none before it.
    pub fn paste_append_new_top_to(&mut self, prev: Option<String>) {
        let Some(prev) = prev else { return };
        if self.paste_buffers.first().map(|b| b.name != prev).unwrap_or(false) {
            let new = self.paste_buffers.remove(0);
            self.paste_notify(false, new.name.clone());
            if let Some(b) = self.paste_buffers.iter_mut().find(|b| b.name == prev) {
                b.data.push_str(&new.data);
                self.paste_notify(true, prev);
            }
        }
    }

    /// Whether this is the hidden `__warm__` pre-spawn server: a server started
    /// ahead of time so the next `new-session` can claim it instead of paying a
    /// cold-start. It has no client and no visible session until it is claimed
    /// and renamed to a real session, so it must sit out anything that assumes a
    /// real, client-facing session - status-interval timers, startup
    /// client-attached/session-created hooks, and the like.
    pub fn is_warm_server(&self) -> bool {
        self.session_name == "__warm__"
    }

    /// Whether this is a HELD standby (issue #734): unclaimed with
    /// `exit-empty` off, so untargeted commands reach it as the namespace's
    /// empty server. Its window and pane are the next session's, not a
    /// session the user has, so commands it answers see no session.
    pub fn is_held_standby(&self) -> bool {
        self.is_warm_server() && !self.exit_empty
    }

    /// Whether this server should run the periodic `status-interval` timer,
    /// which fires user `status-interval` hooks and re-renders the status line
    /// so time formats (`%H:%M:%S`, `%r`, ...) stay current.
    ///
    /// The `__warm__` server has no clients and no visible status bar, so it must
    /// not run this timer: otherwise a global `status-interval` hook fires twice -
    /// once on the real server and once on the warm one. Once claimed and renamed,
    /// it is no longer warm and runs the timer normally.
    pub fn should_run_status_interval_timer(&self) -> bool {
        self.status_interval > 0 && !self.is_warm_server()
    }

    /// Whether a pane whose shell exited on its own should have its surviving
    /// descendant processes (backgrounded children) force-terminated when the
    /// pane is pruned. Controlled by the `@kill-descendants` user option;
    /// defaults to on because Windows has no SIGHUP/pty process groups, so
    /// without the sweep those descendants (and their conhosts) leak.
    ///
    /// `set -g @kill-descendants off` restores tmux-on-Unix semantics, where a
    /// deliberately backgrounded process outlives its pane's shell. Explicit
    /// kill-pane/kill-window/kill-session paths always kill the full tree,
    /// matching psmux's long-standing behavior, and are not affected by this.
    pub fn kill_descendants_on_exit(&self) -> bool {
        match crate::server::options::pane_user_option(self, None, None, "@kill-descendants") {
            Some(v) => !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "off" | "0" | "false" | "no"
            ),
            None => true,
        }
    }

    /// Opt-in self-heal for shells that crash immediately after spawn (issue
    /// #450). When a newly created pane's shell exits within
    /// `HEAL_CRASHED_PANE_GRACE` of being spawned, treat it as a
    /// crash-on-startup (rather than a deliberate `exit`) and respawn a fresh
    /// shell in place instead of pruning the window. Defaults OFF because it is
    /// only needed on environments where pwsh's non-PSReadLine fallback reader
    /// FailFasts on the first ConPTY read; enable per-user with
    /// `set -g @heal-crashed-panes on`.
    pub fn heal_crashed_panes(&self) -> bool {
        match crate::server::options::pane_user_option(self, None, None, "@heal-crashed-panes") {
            Some(v) => matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "on" | "1" | "true" | "yes"
            ),
            None => false,
        }
    }

    /// Register a newly attached client exactly once.
    ///
    /// A persistent connection can deliver more than one attach command for
    /// the same server-assigned client id.  Treating each command as a new
    /// client desynchronizes `attached_clients` from `client_registry`, because
    /// the registry entry is naturally unique while the counter is not.
    /// Returns `true` only when a new registry entry was inserted.
    pub fn register_client(&mut self, cid: u64, is_control: bool) -> bool {
        self.register_client_with_pid(cid, is_control, None)
    }

    /// [`register_client`](Self::register_client) for a client whose process
    /// id is known, which then also names it.
    ///
    /// tmux names a client after its tty, which is unique on the machine and
    /// stays the same when the client switches session. psmux clients have no
    /// tty, and the connection id this name used to be built from is only
    /// unique inside ONE session's server: two sessions each had a
    /// `/dev/pts/6`, so `display-message -c /dev/pts/6` could not say which
    /// one it meant (issue #724). The client's pid has both of tmux's
    /// properties, so it is the number in the name whenever it is known.
    pub fn register_client_with_pid(&mut self, cid: u64, is_control: bool, pid: Option<u32>) -> bool {
        if self.client_registry.contains_key(&cid) {
            return false;
        }

        // A confirm prompt that is open while no client is attached was asked
        // of nobody on a screen: a script opened it to answer it itself with
        // send-keys or confirm-respond. The first client to attach did not
        // ask for it, so it is dropped rather than shown; shown, it took that
        // client's first key as its answer (prefix, then the `:` and the
        // command it was typing). tmux never has such a prompt: it refuses
        // confirm-before with `no current client` (cmd-find.c:1298).
        if !is_control
            && matches!(self.mode, Mode::ConfirmMode { .. })
            && !self.client_registry.values().any(|ci| !ci.is_control)
        {
            self.mode = Mode::Passthrough;
        }

        let tty = client_tty_name(cid, pid);
        self.client_registry.insert(cid, ClientInfo {
            id: cid,
            width: self.client_area.width,
            height: self.client_area.height,
            connected_at: std::time::Instant::now(),
            last_activity: std::time::Instant::now(),
            tty_name: tty,
            is_control,
            termfeatures: TerminalFeatures::from_bits(
                TerminalFeatures::COLOR_256.bits() | TerminalFeatures::RGB.bits()
                    | TerminalFeatures::HYPERLINKS.bits() | TerminalFeatures::TITLE.bits(),
            ),
            term: String::new(),
            last_session: None,
            pid: pid.unwrap_or(0),
            readonly: false,
            focused: false,
        });
        self.attached_clients = self.attached_clients.saturating_add(1);
        // Preserve the existing distinction between an interactive TUI client
        // and a control-mode client: only the former becomes the latest client
        // used for terminal sizing/input routing.
        if !is_control {
            self.latest_client_id = Some(cid);
        }
        true
    }

    /// The size a control client set with `refresh-client -C WxH` is its own
    /// size, as tmux's tty_set_size makes it (cmd-refresh-client.c:101), so
    /// `#{client_width}`, `#{client_height}` and list-clients answer with it.
    pub fn set_control_client_size(&mut self, cid: u64, width: u16, height: u16) {
        if let Some(info) = self.client_registry.get_mut(&cid) {
            info.width = width;
            info.height = height;
        }
    }

    /// A prompt request is over (answered, cancelled, or its client is gone):
    /// forget it and release the command line waiting for it, if any.
    pub fn finish_prompt_request(&mut self, id: u64) {
        if self.prompt_request.as_ref().is_some_and(|r| r.id == id) {
            self.prompt_request = None;
        }
        self.prompt_waiters.retain(|(wid, tx)| {
            if *wid == id {
                let _ = tx.send(String::new());
                false
            } else {
                true
            }
        });
    }

    /// Reap a dead client's `client_registry` entry exactly once, keeping the
    /// `attached_clients` counter in lock-step with the registry.
    ///
    /// Returns `true` only when an entry was actually present and removed, so
    /// callers run teardown side effects (resize, hooks, destroy-unattached)
    /// only on a real reap. It is idempotent: a second reap of the same `cid`
    /// is a safe no-op that leaves `attached_clients` untouched. This prevents
    /// the over-decrement that a duplicate `ClientDetach` for one `cid` would
    /// otherwise cause (registry entry present ⟺ counted, guaranteed by
    /// `ClientAttach` incrementing and inserting together).
    pub fn reap_client(&mut self, cid: u64) -> bool {
        self.client_sizes.remove(&cid);
        self.ignore_size_clients.remove(&cid);
        // A prompt request for a client that is gone can never be answered:
        // drop it and let the command line waiting on it go.
        if self.prompt_request.as_ref().is_some_and(|r| r.client_id == cid) {
            if let Some(req) = self.prompt_request.take() {
                self.finish_prompt_request(req.id);
            }
        }
        if self.client_registry.remove(&cid).is_some() {
            self.attached_clients = self.attached_clients.saturating_sub(1);
            self.client_prefix_active = false;
            // A detaching client takes its `switch-client -T` latch with it
            // (issue #640): the next client starts in the default table.
            self.current_key_table = None;
            if self.latest_client_id == Some(cid) {
                self.latest_client_id = self.client_registry.keys().max().copied();
            }
            // Record whether the connection was still tracked at reap time.
            // That is the normal order for a detach the client asked for
            // (`client-detach` on its own connection, prefix d): the registry
            // entry goes first and the client closes the socket itself right
            // after. It is only a fault when no such request precedes it and
            // no `client-reader` line follows, which is the deaf client that
            // `teardown_client_connection` exists to prevent.
            if has_persistent_stream(cid) {
                crate::debug_log::server_log(
                    "client-reap",
                    &format!("client {cid}: registry entry reaped, stream still registered (expected for a client initiated detach)"),
                );
            }
            true
        } else {
            false
        }
    }

    /// True when `window_indices` is a valid parallel array for `windows`.
    /// When false (e.g. a mock AppState that pushed windows directly), the
    /// index helpers use the legacy affine mapping so existing behavior holds.
    pub fn window_indices_valid(&self) -> bool {
        self.window_indices.len() == self.windows.len() && !self.windows.is_empty()
    }

    /// move-window: give the active window display index `target`, then keep the
    /// arrays sorted by index. Refuses (returns false) if another window already
    /// holds `target`, matching tmux. Returns false when indices are not tracked
    /// so the caller can use the legacy Vec-position move.
    pub fn move_active_window_to_index(&mut self, target: usize) -> bool {
        let pos = self.active_idx;
        self.move_window_to_index(pos, target).is_ok()
    }

    /// move-window for an arbitrary source: give the window at Vec position
    /// `pos` the display index `target`, then keep the arrays sorted by index.
    ///
    /// tmux (server_link_window) refuses when another window already holds the
    /// destination index unless the caller killed the occupant first (-k), and
    /// reports it as `index in use: N` at exit 1. That refusal used to be a
    /// bare `false` that every caller discarded, so the command exited 0 having
    /// done nothing (issue #602).
    pub fn move_window_to_index(&mut self, pos: usize, target: usize) -> Result<(), String> {
        if self.windows.is_empty() { return Err("can't find window".to_string()); }
        if !self.window_indices_valid() {
            // A state that pushed windows straight onto the Vec (mock AppState,
            // and any path that skipped `on_window_appended`) has no parallel
            // array. `win_pos`/`win_display_index` already fall back to the
            // affine pos+base mapping there, so materialise exactly that rather
            // than refusing: the alternative was a legacy Vec-position splice
            // whose result did not match tmux for any layout with a gap.
            let base = self.window_base_index;
            self.window_indices = (0..self.windows.len()).map(|i| i + base).collect();
        }
        if pos >= self.windows.len() {
            return Err(format!("can't find window: {}", pos));
        }
        if let Some(p) = self.win_pos(target) {
            if p != pos { return Err(format!("index in use: {}", target)); }
            return Ok(()); // already at target
        }
        self.window_indices[pos] = target;
        self.resort_windows_by_index();
        Ok(())
    }

    /// Make room at display index `idx` by pushing every window at `idx` or
    /// above one index higher, tmux's `winlink_shuffle_up`. Used by
    /// move-window/link-window `-a` (after) and `-b` (before).
    pub fn shuffle_window_indices_up(&mut self, idx: usize) {
        if !self.window_indices_valid() { return; }
        for wi in self.window_indices.iter_mut() {
            if *wi >= idx { *wi += 1; }
        }
    }

    /// tmux's `winlink_shuffle_up` exactly: free the index after (or, with
    /// `before`, at) the window at Vec position `pos` by moving the run of
    /// windows that starts there up by one, stopping at the first gap. Windows
    /// above that gap keep their numbers. Returns the freed display index.
    pub fn shuffle_up_at(&mut self, pos: usize, before: bool) -> Option<usize> {
        if pos >= self.windows.len() { return None; }
        if !self.window_indices_valid() {
            let base = self.window_base_index;
            self.window_indices = (0..self.windows.len()).map(|i| i + base).collect();
        }
        let base_idx = self.window_indices[pos];
        let idx = if before { base_idx } else { base_idx.checked_add(1)? };
        let mut last = idx;
        while self.win_pos(last).is_some() { last = last.checked_add(1)?; }
        for wi in self.window_indices.iter_mut() {
            if *wi >= idx && *wi < last { *wi += 1; }
        }
        Some(idx)
    }

    /// Resolve a `new-window` the way tmux's cmd_new_window_exec does, up to
    /// (not including) the spawn: the `-t` window part, `-S`, the `-a`/`-b`
    /// shuffle and the "index N in use" check. The shuffle is applied here,
    /// as tmux applies it before spawn_window. The error is what tmux prints.
    pub fn plan_new_window(
        &mut self,
        placement: &NewWindowPlacement,
        name: Option<&str>,
        detached: bool,
    ) -> Result<NewWindowPlan, String> {
        // (wl, idx): the target window's Vec position, if it names one, and
        // the requested display index (tmux target->wl / target->idx).
        let active = if self.windows.is_empty() { None } else { Some(self.active_idx.min(self.windows.len() - 1)) };
        let (wl, idx): (Option<usize>, Option<usize>) = match placement.target.as_deref().map(str::trim) {
            None | Some("") => (active, None),
            Some(t) => {
                let t = crate::cli::strip_exact_match_prefix(t);
                match t.split_once(':') {
                    Some((_, w)) if crate::cli::strip_exact_match_prefix(w.trim()).is_empty() => (active, None),
                    Some(_) => {
                        if let Some(s) = crate::commands::foreign_session_in_spec(self, t) {
                            return Err(format!("new-window: target is in session {} (each session runs in its own psmux server)", s));
                        }
                        match self.resolve_window_spec(t, true)? {
                            WindowTarget::Pos(p) => (Some(p), Some(self.win_display_index(p))),
                            WindowTarget::FreeIndex(i) => (None, Some(i)),
                        }
                    }
                    None => {
                        // No colon: tmux's cmd_find_get_window tries a window of
                        // the current session first, then a session.
                        match self.resolve_window_spec(t, true) {
                            Ok(WindowTarget::Pos(p)) => (Some(p), Some(self.win_display_index(p))),
                            Ok(WindowTarget::FreeIndex(i)) => (None, Some(i)),
                            Err(_) => (active, None),
                        }
                    }
                }
            }
        };
        if placement.select_existing && idx.is_none() {
            if let Some(n) = name {
                let mut hit = None;
                for (i, w) in self.windows.iter().enumerate() {
                    if w.name != n { continue; }
                    if hit.is_some() { return Err(format!("multiple windows named {}", n)); }
                    hit = Some(i);
                }
                if let Some(p) = hit {
                    return Ok(NewWindowPlan::SelectExisting(if detached { None } else { Some(p) }));
                }
            }
        }
        let mut idx = idx;
        if placement.after || placement.before {
            if let Some(p) = wl {
                if let Some(i) = self.shuffle_up_at(p, placement.before) { idx = Some(i); }
            }
        }
        // No index: tmux's `-1 - base-index`, the first free index from the
        // current base-index up (spawn.c), not one past the highest window.
        if idx.is_none() && !self.windows.is_empty() {
            idx = Some(self.next_window_index());
        }
        let mut kill_pos = None;
        if let Some(i) = idx {
            if let Some(p) = self.win_pos(i) {
                if !placement.kill { return Err(format!("create window failed: index {} in use", i)); }
                kill_pos = Some(p);
            }
        }
        Ok(NewWindowPlan::Create { index: idx, kill_pos })
    }

    /// Renumber every window contiguously from `base-index`, tmux's
    /// `session_renumber_windows` (what `move-window -r` runs).
    pub fn renumber_windows(&mut self) {
        if !self.window_indices_valid() { return; }
        self.renumber_windows_contiguous();
    }

    /// Apply one move-window request, tmux cmd-move-window.c order of
    /// operations, shared by the server, the CLI and the in-process command
    /// prompt so all three agree (issue #602).
    ///
    /// `src`/`dst` are RAW target specs. The error string is what tmux prints
    /// on stderr and exits 1 with; `-k` (kill the occupant of an index already
    /// in use) is the caller's job, because only the server owns PTY teardown:
    /// it sees `index in use: N` and may kill and retry.
    pub fn move_window(
        &mut self,
        src: Option<&str>,
        dst: Option<&str>,
        detach: bool,
        renumber: bool,
        after: bool,
        before: bool,
    ) -> Result<(), String> {
        // -r renumbers the session and ignores the window target entirely.
        if renumber {
            self.renumber_windows();
            return Ok(());
        }
        if self.windows.is_empty() { return Err("can't find window".to_string()); }
        // Source: -s, else the current window (tmux's `.source` default).
        let spos = match src {
            Some(s) => self.resolve_window_spec(s, false)?.pos()
                .ok_or_else(|| format!("can't find window: {}", s))?,
            None => self.active_idx.min(self.windows.len() - 1),
        };
        // Destination resolved with CMD_FIND_WINDOW_INDEX, so a number naming
        // no window is a free slot rather than an error. A bare `move-window`
        // with no -t takes the next free index.
        let mut idx = match dst {
            Some(d) => match self.resolve_window_spec(d, true)? {
                WindowTarget::Pos(p) => self.win_display_index(p),
                WindowTarget::FreeIndex(i) => i,
            },
            None => self.next_window_index(),
        };
        // -a / -b push the destination and everything above it up by one so the
        // moved window lands after / before the target (winlink_shuffle_up).
        if after || before {
            if after { idx += 1; }
            self.shuffle_window_indices_up(idx);
        }
        if self.win_display_index(spos) == idx { return Ok(()); }
        let moved_id = self.windows.get(spos).map(|w| w.id);
        // Occupied and no -k: tmux's "index in use: N" at exit 1. This used to
        // be a discarded `false`, so the command exited 0 having done nothing.
        if let Some(occupant) = self.win_pos(idx) {
            if occupant != spos { return Err(format!("index in use: {}", idx)); }
        }
        self.move_window_to_index(spos, idx)?;
        // Without -d the moved window becomes current and the window that WAS
        // current becomes the last window (tmux passes `!dflag` to
        // server_link_window as its select flag).
        if !detach {
            if let Some(id) = moved_id {
                if let Some(newpos) = self.windows.iter().position(|w| w.id == id) {
                    let prev = self.active_idx;
                    if prev != newpos {
                        self.last_window_idx = prev;
                        self.active_idx = newpos;
                    }
                }
            }
        }
        Ok(())
    }

    /// Vec position of the window a move-window `-k` would have to kill first:
    /// the current occupant of the destination index, when it is not the source
    /// itself. Only the server can act on it (PTY teardown lives there).
    pub fn move_window_kill_target(
        &self,
        src: Option<&str>,
        dst: Option<&str>,
    ) -> Option<usize> {
        let d = dst?;
        let spos = match src {
            Some(s) => self.resolve_window_spec(s, false).ok()?.pos()?,
            None => self.active_idx,
        };
        match self.resolve_window_spec(d, true).ok()? {
            WindowTarget::Pos(p) if p != spos => Some(p),
            _ => None,
        }
    }

    /// Resolve a tmux window target spec against this session, the single
    /// resolver every window-target path shares (issue #602).
    ///
    /// `spec` is a whole `-t`/`-s` value: an optional `session:` prefix is
    /// dropped, because routing already picked the server. What is left is
    /// resolved the way tmux's `cmd_find_get_window_with_session` does, in the
    /// same order: `@id`, `+N`/`-N` offsets, the symbolic `!`/`^`/`$` (and
    /// their `{last}`/`{start}`/`{end}`/`{next}`/`{previous}` spellings), a
    /// display index, then an exact window name.
    ///
    /// `index_ok` mirrors tmux's `CMD_FIND_WINDOW_INDEX`, which only
    /// move-window's and link-window's `-t` set:
    ///   * set   - `+N`/`-N` are ARITHMETIC on the current window's display
    ///             index, and a number naming no window is a free destination
    ///             index rather than an error.
    ///   * clear - `+N`/`-N` step N places through the session's ordered window
    ///             list, wrapping (tmux `winlink_next_by_number`), and a number
    ///             naming no window is `can't find window: N`.
    ///
    /// Before this existed, `swap-window -t +1` reached the server as the
    /// unsigned 1 (Rust's `usize` parser accepts a leading `+`), `-t -1` never
    /// left the CLI because it was read as a session name, and an index that
    /// named no window silently fell back to a raw Vec position.
    pub fn resolve_window_spec(&self, spec: &str, index_ok: bool) -> Result<WindowTarget, String> {
        let raw = spec.trim();
        // Drop a leading `session:`; tmux splits on the FIRST colon too.
        let body = match raw.find(':') { Some(p) => &raw[p + 1..], None => raw };
        let body = body.trim();
        // tmux's `=` exact-match marker (#558) sets CMD_FIND_EXACT_WINDOW and
        // is not part of the name; `cmd_find_target` strips it before the
        // resolver ever sees the token. psmux only ever matches a window name
        // exactly anyway, so dropping it is the whole of it. Without this
        // `select-window -t :=2` looked for a window literally called "=2"
        // (#693 item 4 routed select-window through here).
        let body = crate::cli::strip_exact_match_prefix(body);
        // tmux reports only the WINDOW part: `swap-window -t p:77` prints
        // "can't find window: 77", not the whole "p:77".
        let missing = || format!("can't find window: {}", body);
        if self.windows.is_empty() { return Err(missing()); }
        let last_pos = self.windows.len() - 1;
        // `sess:` with nothing after it (and a bare `-t sess`) means the
        // session's current window.
        if body.is_empty() { return Ok(WindowTarget::Pos(self.active_idx.min(last_pos))); }
        // tmux's symbolic spellings (cmd-find.c window_table).
        let body = match body {
            "{start}" => "^",
            "{last}" => "!",
            "{end}" => "$",
            "{next}" => "+",
            "{previous}" => "-",
            other => other,
        };
        if let Some(id) = body.strip_prefix('@') {
            let id: usize = id.parse().map_err(|_| missing())?;
            return self.windows.iter().position(|w| w.id == id)
                .map(WindowTarget::Pos).ok_or_else(missing);
        }
        if let Some(digits) = body.strip_prefix(['+', '-']) {
            let forward = body.starts_with('+');
            if !digits.is_empty() && !digits.chars().all(|c| c.is_ascii_digit()) {
                return Err(missing());
            }
            let n: usize = if digits.is_empty() { 1 } else { digits.parse().map_err(|_| missing())? };
            let cur = self.active_idx.min(last_pos);
            if index_ok {
                // CMD_FIND_WINDOW_INDEX: arithmetic on the display index.
                let base = self.win_display_index(cur);
                let idx = if forward {
                    base.checked_add(n).ok_or_else(missing)?
                } else {
                    base.checked_sub(n).ok_or_else(missing)?
                };
                return Ok(match self.win_pos(idx) {
                    Some(p) => WindowTarget::Pos(p),
                    None => WindowTarget::FreeIndex(idx),
                });
            }
            // winlink_next_by_number / winlink_previous_by_number: N steps
            // through the ordered list, wrapping at either end. NOT index
            // arithmetic: with windows 0, 2, 9, 10, `+1` from 2 is 9.
            let len = self.windows.len();
            let step = n % len;
            let pos = if forward { (cur + step) % len } else { (cur + len - step) % len };
            return Ok(WindowTarget::Pos(pos));
        }
        match body {
            "!" => {
                match self.last_window_pos() { Some(p) => Ok(WindowTarget::Pos(p)), None => Err(missing()) }
            }
            "^" => Ok(WindowTarget::Pos(0)),
            "$" => Ok(WindowTarget::Pos(last_pos)),
            _ => {
                if body.chars().all(|c| c.is_ascii_digit()) {
                    if let Ok(idx) = body.parse::<usize>() {
                        if let Some(p) = self.win_pos(idx) { return Ok(WindowTarget::Pos(p)); }
                        if index_ok { return Ok(WindowTarget::FreeIndex(idx)); }
                        return Err(missing());
                    }
                }
                // Exact name. tmux refuses an ambiguous match rather than
                // picking one, so more than one hit is still "can't find".
                let mut hit = None;
                for (i, w) in self.windows.iter().enumerate() {
                    if w.name == body {
                        if hit.is_some() { return Err(missing()); }
                        hit = Some(i);
                    }
                }
                hit.map(WindowTarget::Pos).ok_or_else(missing)
            }
        }
    }

    /// Resolve the `-t` of a command that acts on an existing window
    /// (kill-window, rename-window, ...) to its Vec position, the way tmux's
    /// cmd_find_get_window does (cmd-find.c:328): `sess:win` is the window
    /// part in this session, and a target without a colon is a window of
    /// this session first (index, name, `@id`, `+`/`-`/`!`/`^`/`$`) and then
    /// this session's name, meaning its current window. Anything else is
    /// "can't find window: X"; it never falls back to the current window.
    pub fn resolve_window_target(&self, spec: &str) -> Result<usize, String> {
        let spec = spec.trim();
        let plain = crate::cli::strip_exact_match_prefix(spec);
        if !spec.contains(':') && !plain.is_empty() && plain == self.session_name {
            if let Ok(WindowTarget::Pos(p)) = self.resolve_window_spec(spec, false) {
                return Ok(p);
            }
            return Ok(self.active_idx.min(self.windows.len().saturating_sub(1)));
        }
        match self.resolve_window_spec(spec, false)? {
            WindowTarget::Pos(p) => Ok(p),
            WindowTarget::FreeIndex(i) => Err(format!("can't find window: {}", i)),
        }
    }

    /// Display (tmux-style) index of the window at Vec position `pos`.
    pub fn win_display_index(&self, pos: usize) -> usize {
        if self.window_indices_valid() {
            self.window_indices.get(pos).copied()
                .unwrap_or(pos + self.window_base_index)
        } else {
            pos + self.window_base_index
        }
    }

    /// Vec position of the window whose display index is `display`, if any.
    pub fn win_pos(&self, display: usize) -> Option<usize> {
        if self.window_indices_valid() {
            self.window_indices.iter().position(|&x| x == display)
        } else if display >= self.window_base_index {
            let pos = display - self.window_base_index;
            if pos < self.windows.len() { Some(pos) } else { None }
        } else {
            None
        }
    }

    /// Next display index for an appended window: one past the current highest
    /// so the parallel array stays sorted without reordering. (tmux also fills
    /// interior gaps; psmux appends to avoid reshuffling `active_idx`, which the
    /// detached new-window restore relies on. Gaps from kills still persist.)
    ///
    /// Derived purely from `window_indices` (not `windows.len()`): this is called
    /// from `on_window_appended` *after* the window was pushed, so the two arrays
    /// are momentarily out of sync and a length-based computation would collide
    /// with an existing index.
    pub fn alloc_window_index(&self) -> usize {
        self.window_indices.iter().copied().max()
            .map(|m| m + 1)
            .unwrap_or(self.window_base_index)
    }

    /// Where tmux puts a window that was given no index: the first index from
    /// the CURRENT `base-index` up that no window holds, wrapping past the
    /// largest index to 0 (spawn.c / session_attach pass `-1 - base-index`,
    /// winlink_next_index in window.c). Existing windows keep their numbers
    /// when base-index changes; only this lookup reads it.
    pub fn next_window_index(&self) -> usize {
        const MAX: usize = i32::MAX as usize;
        let start = self.window_base_index.min(MAX);
        let mut i = start;
        loop {
            if self.win_pos(i).is_none() { return i; }
            i = if i >= MAX { 0 } else { i + 1 };
            if i == start { return self.alloc_window_index(); }
        }
    }

    /// `set base-index N`. tmux reads base-index only when it gives a window
    /// an index (new-window, move-window, break-pane, link-window, a new
    /// session) and when it renumbers (renumber-windows, move-window -r), so a
    /// change leaves every existing window's number alone (#1164).
    ///
    /// The one exception is psmux's own: while the startup config is still
    /// running (`startup_numbering`), the windows psmux already made stand in
    /// for the ones tmux would only make after the config, so they move with
    /// the base, keeping their gaps.
    pub fn set_window_base_index(&mut self, new_base: usize) {
        let old_base = self.window_base_index;
        if self.startup_numbering && new_base != old_base && self.window_indices_valid() {
            let delta = new_base as isize - old_base as isize;
            for wi in self.window_indices.iter_mut() {
                *wi = (*wi as isize + delta).max(0) as usize;
            }
        }
        self.window_base_index = new_base;
    }

    /// Rewrite indices to contiguous base, base+1, ... in Vec order.
    /// tmux does this only when `renumber-windows` is on.
    fn renumber_windows_contiguous(&mut self) {
        for i in 0..self.window_indices.len() {
            self.window_indices[i] = i + self.window_base_index;
        }
    }

    /// Keep `windows` and `window_indices` sorted ascending by index, preserving
    /// which window is active by re-resolving `active_idx` via the window id.
    /// `last_window_idx` is a Vec position too and is re-resolved the same way,
    /// or a move-window would leave `#{window_last_flag}` pointing at whichever
    /// window happened to slide into the old slot.
    fn resort_windows_by_index(&mut self) {
        if !self.window_indices_valid() { return; }
        let active_id = self.windows.get(self.active_idx).map(|w| w.id);
        let last_id = self.windows.get(self.last_window_idx).map(|w| w.id);
        let mut order: Vec<usize> = (0..self.windows.len()).collect();
        order.sort_by_key(|&i| self.window_indices[i]);
        if order.iter().enumerate().all(|(i, &o)| i == o) { return; } // already sorted
        let mut new_windows: Vec<Window> = Vec::with_capacity(self.windows.len());
        let mut new_indices: Vec<usize> = Vec::with_capacity(self.windows.len());
        for &i in &order {
            new_indices.push(self.window_indices[i]);
        }
        // Move windows out in the new order without cloning.
        let mut taken: Vec<Option<Window>> = self.windows.drain(..).map(Some).collect();
        for &i in &order {
            new_windows.push(taken[i].take().unwrap());
        }
        self.windows = new_windows;
        self.window_indices = new_indices;
        if let Some(aid) = active_id {
            if let Some(p) = self.windows.iter().position(|w| w.id == aid) {
                self.active_idx = p;
            }
        }
        if let Some(lid) = last_id {
            if let Some(p) = self.windows.iter().position(|w| w.id == lid) {
                self.last_window_idx = p;
            }
        }
    }

    /// Call right after a new window was pushed onto `windows`. Assigns it the
    /// next display index (append semantics; see `alloc_window_index`). Does not
    /// touch `active_idx` — the caller owns that. Only maintains the parallel
    /// array when it was already in sync (or when this is the first window), so
    /// mock AppState that pushes windows directly stays in affine-fallback mode.
    pub fn on_window_appended(&mut self) {
        if self.window_indices.len() + 1 == self.windows.len() {
            let idx = self.alloc_window_index();
            self.window_indices.push(idx);
        }
    }

    /// The last window's Vec position, or None when the session has none.
    ///
    /// tmux keeps the current window off the session's last-window stack
    /// (session.c:508-509 removes it before pushing the old current), so
    /// `#{window_last_flag}` (format.c:3120) is never 1 on the current window
    /// and `last-window` there is `no last window` (cmd-select-window.c:118).
    /// `last_window_idx` is a single Vec slot, so it can equal the current
    /// window (a kill that hands focus to it, for one); that reads as none.
    /// `pane-base-index` for the window at Vec position `idx`: its own value
    /// (`set -w`), else the global one. tmux keeps it in each window's option
    /// table (options-table.c:1552-1554, OPTIONS_TABLE_WINDOW) and reads it
    /// from `w->options` (window.c:1124, :1162), so `set -w -t :1
    /// pane-base-index 1` renumbers window 1 only.
    pub fn pane_base_index_of(&self, idx: usize) -> usize {
        self.windows
            .get(idx)
            .and_then(|w| w.window_options.get("pane-base-index"))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(self.pane_base_index)
    }

    pub fn last_window_pos(&self) -> Option<usize> {
        let p = self.last_window_idx;
        let current = self.temp_focus_saved_active.unwrap_or(self.active_idx);
        (p < self.windows.len() && p != current).then_some(p)
    }

    /// Call right after `windows.remove(pos)`. Drops the parallel index and,
    /// when `renumber-windows` is on, renumbers the survivors contiguously.
    /// The last window slot follows its window down, or is cleared when the
    /// removed window WAS the last window (tmux winlink_stack_remove in
    /// session_detach), instead of naming whatever slid into the slot.
    pub fn on_window_removed(&mut self, pos: usize) {
        if self.last_window_idx == pos {
            self.last_window_idx = NO_LAST_WINDOW;
        } else if self.last_window_idx != NO_LAST_WINDOW && self.last_window_idx > pos {
            self.last_window_idx -= 1;
        }
        if self.window_indices.len() == self.windows.len() + 1 && pos < self.window_indices.len() {
            self.window_indices.remove(pos);
            if self.renumber_windows {
                self.renumber_windows_contiguous();
            }
        }
        let live_ids: std::collections::HashSet<usize> =
            self.windows.iter().map(|window| window.id).collect();
        self.manual_window_sizes
            .retain(|window_id, _| live_ids.contains(window_id));
    }

    /// Create a new AppState with sensible defaults.
    /// Caller should set `session_name` and call `load_config()` after construction.
    pub fn new(session_name: String) -> Self {
        Self {
            windows: Vec::new(),
            active_idx: 0,
            temp_focus_saved_active: None,
            hook_depth: 0,
            mode: Mode::Passthrough,
            clock_panes: Vec::new(),
            escape_time_ms: DEFAULT_ESCAPE_TIME_MS,
            repeat_time_ms: 500,
            prefix_repeating: false,
            prefix_key: Some((crossterm::event::KeyCode::Char('b'), crossterm::event::KeyModifiers::CONTROL)),
            prefix2_key: None,
            prediction_dimming: std::env::var("PSMUX_DIM_PREDICTIONS")
                .map(|v| v == "1" || v.to_lowercase() == "true")
                .unwrap_or(false),
            allow_predictions: false,
            drag: None,
            float_drag: None,
            client_area: Rect { x: 0, y: 0, width: 120, height: 30 },
            last_window_area: Rect { x: 0, y: 0, width: 120, height: 30 },
            mouse_enabled: true,
            bold_is_bright: true,
            sixel: SixelMode::Auto,
            shipped_image_ids: std::collections::HashSet::new(),
            host_colors: std::env::var("PSMUX_HOST_COLORS").ok()
                .map(|s| HostColors::from_spec(&s))
                .filter(|hc| hc.has_any() || hc.dark.is_some()),
            scroll_enter_copy_mode: true,
            mouse_drag_enter_copy_mode: false,
            ctrl_wheel_zoom: false,
            pwsh_mouse_selection: false,
            mouse_selection: true,
            mouse_selection_force: false,
            paste_detection: true,
            choose_tree_preview: false,
            paste_buffers: Vec::new(),
            named_buffers: std::collections::HashMap::new(),
            paste_next_index: 0,
            status_left: "[#S] ".to_string(),
            status_right: "#{?window_bigger,[#{window_offset_x}#,#{window_offset_y}] ,}\"#{=21:pane_title}\" %H:%M %d-%b-%y".to_string(),
            window_base_index: 0,
            startup_numbering: false,
            window_indices: Vec::new(),
            copy_anchor: None,
            copy_anchor_scroll_offset: 0,
            copy_pos_scroll_offset: None,
            copy_pos: None,
            copy_mouse_down_cell: None,
            copy_pos_published: None,
            copy_scroll_offset: 0,
            copy_selection_mode: SelectionMode::Char,
            copy_count: None,
            copy_search_query: String::new(),
            copy_search_matches: Vec::new(),
            copy_search_idx: 0,
            copy_search_forward: true,
            copy_find_char_pending: None,
            copy_text_object_pending: None,
            copy_register_pending: false,
            copy_register: None,
            clipboard_paste_pending: None,
            copy_mark: None,
            copy_last_jump: None,
            copy_last_col: (0, 0),
            copy_refresh_live: false,
            copy_refresh_version: 0,
            prompt_saved: None,
            copy_search_history: Vec::new(),
            copy_goto_history: Vec::new(),
            copy_search_marks: false,
            copy_hide_position: false,
            copy_scroll_exit: false,
            auto_named_from_child: std::collections::HashSet::new(),
            name_check_stale: std::collections::HashSet::new(),
            copy_needs_redraw: false,
            in_process_option_writes: Vec::new(),
            named_registers: std::collections::HashMap::new(),
            display_map: Vec::new(),
            key_tables: std::collections::HashMap::new(),
            current_key_table: None,
            control_rx: None,
            control_tx: None,
            control_port: None,
            session_key: String::new(),
            run_shell_rx: None,
            run_shell_tx: None,
            format_job_rx: None,
            format_job_tx: None,
            session_name,
            // Not allocated here. `allocate_session_id` reads and writes the
            // `next_session_id` counter in the data directory, so constructing
            // a state object used to spend a number out of whichever directory
            // the process was pointed at, including a developer's live one from
            // a unit test. A server allocates its own id once it knows it is a
            // server (server/mod.rs), which is also the point where
            // `socket_name` below is finally known.
            session_id: 0,
            socket_name: None,
            attached_clients: 0,
            client_sizes: std::collections::HashMap::new(),
            latest_client_id: None,
            latest_size_client_id: None,
            client_registry: std::collections::HashMap::new(),
            prompt_request: None,
            prompt_request_seq: 0,
            prompt_waiters: Vec::new(),
            popup_waiters: Vec::new(),
            popup_serial: 0,
            popup_exit: None,
            created_at: crate::strftime::now(),
            next_win_id: 1,
            next_pane_id: 1,
            healed_pane_ids: std::collections::HashSet::new(),
            client_prefix_active: false,
            sync_input: false,
            hooks: std::collections::HashMap::new(),
            wait_channels: std::collections::HashMap::new(),
            pipe_panes: Vec::new(),
            last_window_idx: NO_LAST_WINDOW,
            last_pane_path: Vec::new(),
            history_limit: 2000,
            display_time_ms: 750,
            display_panes_time_ms: 1000,
            pane_base_index: 0,
            focus_events: false,
            mode_keys: "emacs".to_string(),
            status_visible: true,
            status_position: "bottom".to_string(),
            // Deliberately the compile-time default, not the environment: a
            // fresh AppState must match the catalog default no matter what
            // PSMUX_PRIORITY happens to be set to in the process that built it
            // (tests-rs/test_option_default_parity.rs). The environment is
            // consulted where the class is actually applied, at startup.
            priority: crate::platform::DEFAULT_PRIORITY.to_string(),
            status_style: "bg=green,fg=black".to_string(),
            status_bg: "default".to_string(),
            status_fg: "default".to_string(),
            default_shell: String::new(),
            word_separators: crate::grid_reader::DEFAULT_WORD_SEPARATORS.to_string(),
            renumber_windows: false,
            automatic_rename: true,
            // tmux's default (options-table.c): a program may not rename the
            // window unless the user allows it (#1162).
            allow_rename: false,
            allow_set_title: false,
            program_status: false,
            monitor_activity: false,
            visual_activity: false,
            activity_action: "other".to_string(),
            silence_action: "other".to_string(),
            remain_on_exit: RemainOnExit::Off,
            destroy_unattached: false,
            exit_empty: true,
            aggressive_resize: false,
            set_titles: false,
            set_titles_string: String::new(),
            update_environment: crate::option_array::OptionArray::with_default(
                crate::option_array::spec("update-environment").expect("update-environment is in ARRAY_OPTIONS"),
            ),
            user_keys: crate::option_array::OptionArray::default(),
            environment: std::collections::HashMap::new(),
            env_scopes: crate::environ::EnvScopes::default(),
            builtin_text_options: std::collections::HashMap::new(),
            server_user_options: std::collections::HashMap::new(),
            global_session_user_options: std::collections::HashMap::new(),
            session_user_options: std::collections::HashMap::new(),
            global_window_user_options: std::collections::HashMap::new(),
            user_set_options: std::collections::HashSet::new(),
            session_option_globals: std::collections::HashMap::new(),
            session_array_globals: std::collections::HashMap::new(),
            pane_border_style: String::new(),
            pane_active_border_style: "fg=green".to_string(),
            pane_border_hover_style: "fg=yellow".to_string(),
            window_status_format: "#I:#W#{?window_flags,#{window_flags}, }".to_string(),
            window_status_current_format: "#I:#W#{?window_flags,#{window_flags}, }".to_string(),
            window_status_separator: " ".to_string(),
            window_status_style: String::new(),
            window_status_current_style: String::new(),
            window_status_activity_style: "reverse".to_string(),
            window_status_bell_style: "reverse".to_string(),
            window_status_last_style: String::new(),
            message_style: "bg=yellow,fg=black".to_string(),
            message_command_style: "bg=black,fg=yellow".to_string(),
            mode_style: "bg=yellow,fg=black".to_string(),
            status_left_style: String::new(),
            status_right_style: String::new(),
            marked_pane: None,
            monitor_silence: 0,
            bell_action: "any".to_string(),
            visual_bell: false,
            command_history: Vec::new(),
            command_history_idx: 0,
            command_vi_normal: false,
            status_interval: 15,
            last_status_interval_fire: std::time::Instant::now(),
            format_shell_cache: std::sync::Mutex::new(std::collections::HashMap::new()),
            status_justify: "left".to_string(),
            main_pane_width: "80".to_string(),
            main_pane_height: "24".to_string(),
            status_left_length: 10,
            status_right_length: 40,
            status_lines: 1,
            pane_colours: crate::pane_colours::PaneColours::default(),
            scroll_on_clear: crate::scroll_on_clear::ScrollOnClear::default(),
            cursor_colour: crate::cursor_colour::CursorColourOption::default(),
            style_colours: crate::style_colours::StyleColours::default(),
            theme_moves_seen: 0,
            pane_style_local: false,
            status_format: crate::option_array::OptionArray::with_default(
                crate::option_array::spec("status-format").expect("status-format is in ARRAY_OPTIONS"),
            ),
            window_size: "latest".to_string(),
            default_size: crate::resize_window::DEFAULT_SIZE_TEXT.to_string(),
            manual_window_sizes: std::collections::HashMap::new(),
            allow_passthrough: "off".to_string(),
            host_events: Default::default(),
            copy_command: String::new(),
            command_aliases: std::sync::Arc::new(std::sync::RwLock::new(
                crate::command_alias::CommandAliases::with_defaults(),
            )),
            codepoint_widths: crate::option_array::OptionArray::with_default(
                crate::option_array::spec("codepoint-widths").expect("codepoint-widths is in ARRAY_OPTIONS"),
            ),
            terminal_features: crate::option_array::OptionArray::with_default(
                crate::option_array::spec("terminal-features").expect("terminal-features is in ARRAY_OPTIONS"),
            ),
            terminal_overrides: crate::option_array::OptionArray::with_default(
                crate::option_array::spec("terminal-overrides").expect("terminal-overrides is in ARRAY_OPTIONS"),
            ),
            config_warnings: Vec::new(),
            source_jobs_running: 0,
            config_warn_line: None,
            source_defer: None,
            startup_source_lines: Vec::new(),
            config_made_session: false,
            claim_prepared: None,
            set_clipboard: "external".to_string(),
            clipboard_osc52: None,
            bell_forward: false,
            env_shim: true,
            claude_code_fix_tty: true,
            claude_code_force_interactive: true,
            last_hover_pos: None,
            mouse_fmt: None,
            status_message: None,
            status_message_ignore_keys: None,
            warm_enabled: std::env::var("PSMUX_NO_WARM").map(|v| v != "1" && v != "true").unwrap_or(true),
            allow_alternate_screen: true,
            warm_pane: WarmPool::new(default_warm_pool_size()),
            boot_hold: None,
            pool_trickle: false,
            warm_refill_tx: None,
            warm_refill_rx: None,
            pending_plugin_scripts: Vec::new(),
            ppm_declared: false,
            control_clients: HashMap::new(),
            ignore_size_clients: HashSet::new(),
            control_windows_seen: None,
            session_group: None,
            defaults_suppressed: false,
            copy_mode_defaults_unbound: std::collections::HashSet::new(),
            last_mouse_event: None,
            startup_config_file: None,
            click_state: None,
            click_finish_at: None,
            forwarded_panes: HashMap::new(),
            next_forward_id: 1,
        }
    }

    /// Get the port/key file base name, incorporating socket_name for -L namespace isolation.
    /// When socket_name is set (via -L flag), files are stored as `{socket_name}__{session_name}`.
    /// Otherwise, just the session_name is used.
    pub fn port_file_base(&self) -> String {
        crate::session::session_name_base(self.socket_name.as_deref(), &self.session_name)
    }
}

pub struct DragState {
    pub split_path: Vec<usize>,
    pub kind: LayoutKind,
    pub index: usize,
    pub start_x: u16,
    pub start_y: u16,
    pub left_initial: u16,
    pub _right_initial: u16,
    /// Total pixel dimension of the parent split area along the split axis.
    pub total_pixels: u16,
}

/// An in-progress mouse drag on a floating pane's border (tmux
/// `resize-pane -M` on a floating pane): the top edge moves it, the other
/// edges and the corners resize it, see `floating::drag_step`.
#[derive(Clone, Copy)]
pub struct FloatDrag {
    /// The floating pane's id.
    pub id: usize,
    /// The pointer's last cell in the window, tmux's `m->lx`, `m->ly`: each
    /// step decides from it which part of the border is held.
    pub last: (u16, u16),
}

#[derive(Clone)]
pub enum Action { 
    DisplayPanes, 
    MoveFocus(FocusDir),
    /// Execute an arbitrary tmux-style command string
    Command(String),
    /// Execute multiple tmux-style commands in sequence (`;` chaining)
    CommandChain(Vec<String>),
    /// Common actions with direct handling
    NewWindow,
    SplitHorizontal,
    SplitVertical,
    KillPane,
    NextWindow,
    PrevWindow,
    CopyMode,
    Paste,
    Detach,
    RenameWindow,
    WindowChooser,
    SessionChooser,
    ZoomPane,
    /// Switch to a named key table (switch-client -T)
    SwitchTable(String),
}

/// A key binding. `note` is `bind-key -N`'s text (tmux key_binding.note),
/// what `list-keys -N` shows in place of the command.
#[derive(Clone)]
pub struct Bind { pub key: (KeyCode, KeyModifiers), pub action: Action, pub repeat: bool, pub note: Option<String> }

/// Tiled layout, border settings, and focus state used by chooser previews.
/// Persistent floating panes and pane title bars are not included.
#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub struct PreviewWindowState {
    pub layout: crate::layout::LayoutJson,
    pub border_lines: String,
    pub border_indicators: crate::pane_border::PaneBorderIndicators,
    #[serde(default)]
    pub pane_border_style: Option<String>,
    #[serde(default)]
    pub pane_active_border_style: Option<String>,
    pub floating_pane_focused: bool,
}

/// Parse preview state while accepting the layout-only `window-dump <id>`
/// response.
pub(crate) fn parse_preview_window_state(raw: &str) -> Option<PreviewWindowState> {
    if let Ok(state) = serde_json::from_str(raw) {
        return Some(state);
    }
    let layout = serde_json::from_str(raw).ok()?;
    Some(PreviewWindowState {
        layout,
        border_lines: crate::border_lines::DEFAULT.to_string(),
        border_indicators: crate::pane_border::PaneBorderIndicators::default(),
        pane_border_style: None,
        pane_active_border_style: None,
        floating_pane_focused: false,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowDumpFormat {
    Layout,
    PreviewState,
}

/// The window and/or pane a command's -t names, as `CtrlReq::ValidateTarget`
/// and `CtrlReq::Targeted` carry it.  `win` is a window index or, when
/// `win_is_id` is set, an @id; `win_name` is a window name target.  `pane` is
/// a %id when `pane_is_id` is set, otherwise the pane index as the user wrote
/// it, pane-base-index included, within the target window (the active window
/// when there is no window part); the resolver turns it into a position.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TempTarget {
    pub win: Option<usize>,
    pub win_is_id: bool,
    pub win_name: Option<String>,
    pub pane: Option<usize>,
    pub pane_is_id: bool,
    /// The session the target names explicitly (`sess:...`), checked against
    /// this server's own session before anything else (issue #793). One
    /// server holds one session, so a connection that reaches the wrong
    /// server must get tmux's "can't find session", never act on its own
    /// panes. Always None in a resolved target.
    pub session: Option<String>,
    /// The pane part is checked for existence only (a floating pane counts)
    /// and is NOT part of the resolved target: the command resolves the
    /// pane itself (display-message, capture-pane and kill-pane by %id,
    /// select-pane). Without the check those commands fell back to the
    /// active pane, or did nothing, at exit 0 for a pane that does not exist
    /// (issue #793 follow up). Always false in a resolved target.
    pub pane_check_only: bool,
}

impl TempTarget {
    /// The window and pane halves of a parsed `-s` / `-t` spec (the session
    /// half is the caller's business).
    pub fn from_parsed(pt: &ParsedTarget) -> Self {
        TempTarget {
            win: pt.window,
            win_is_id: pt.window_is_id,
            win_name: pt.window_name.clone(),
            pane: pt.pane,
            pane_is_id: pt.pane_is_id,
            session: None,
            pane_check_only: false,
        }
    }

    /// True when the target names objects by their stable ids (@window and
    /// %pane), the form `ValidateTarget` replies with: a later structural
    /// change (a kill, a split, a swap) can make it vanish but can never make
    /// it name a different pane, which an index can.
    pub fn is_resolved(&self) -> bool {
        self.win_name.is_none()
            && (self.win.is_none() || self.win_is_id)
            && (self.pane.is_none() || self.pane_is_id)
            && (self.win.is_some() || self.pane.is_some())
    }
}

/// The display-message flags the server loop itself has to honour
/// (cmd-display-message.c). `-a`, `-v` and `-p` are applied by the command
/// handler around the request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayFlags {
    /// `-l`: the message is shown unchanged, no format expansion.
    pub literal: bool,
    /// `-N`: key presses do not close the message; only its delay does.
    pub ignore_keys: bool,
}

/// The lines of a runtime source-file kept for the source job (issue #842).
/// tmux runs a sourced file's commands one at a time after the parse
/// (cfg.c:155 to :204); psmux keeps them here from the first command on, the
/// option lines after it too, so they still run in file order.
#[derive(Debug, Default)]
pub struct SourceDefer {
    /// The first command has been reached: every line from here on is kept.
    pub triggered: bool,
    pub lines: Vec<DeferredConfigLine>,
}

/// One kept line, with the file and line it came from for its warnings.
#[derive(Debug, Clone, PartialEq)]
pub struct DeferredConfigLine {
    pub file: String,
    pub line: Option<usize>,
    pub kind: DeferredKind,
    /// The files being sourced where this line was read, outermost first
    /// (config::source_key). A `source-file` it runs later is checked
    /// against them, so a file cannot source itself through the job either.
    pub ancestors: Vec<String>,
}

/// What config::source_runtime returns: the lines kept for the source job,
/// and the errors found while parsing, which are every warning the parse
/// recorded: in a runtime source each is an error for the client, as tmux
/// reports a missing file or an invalid option (issue #842).
#[derive(Debug, Default)]
pub struct SourceParse {
    pub lines: Vec<DeferredConfigLine>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DeferredKind {
    /// A command, run through the connection dispatcher.
    Command(String),
    /// A line the config parser applies itself (`set`, `bind`, `source-file`,
    /// `if-shell`, ...), parsed again on the server loop when its turn comes.
    Directive(String),
    /// A whole `if-shell ... { } { }` block, as text for parse_config_content,
    /// so its condition is tested when its turn comes, not at parse time.
    Block(String),
}

/// What a client that ran `source-file` is told once the file has run: the
/// output of its commands and the errors they reported.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct SourceOutcome {
    pub output: String,
    pub errors: Vec<String>,
}

/// The result of parsing one kept config line: its warnings, and any lines it
/// kept in turn (a `source-file`'s commands, an `if-shell` branch).
#[derive(Debug, Default)]
pub struct SourceReplayResult {
    pub warnings: Vec<String>,
    pub deferred: Vec<DeferredConfigLine>,
}

/// The answer to CtrlReq::SourceReplayRun: one result per line parsed, in
/// order, and the lines after the last one, not parsed because that one kept
/// lines that run first.
#[derive(Debug, Default)]
pub struct SourceReplayRunResult {
    pub results: Vec<SourceReplayResult>,
    pub rest: Vec<DeferredConfigLine>,
}

/// The move of a `select-window -n`, `-p` or `-l`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelativeWindow { Next, Prev, Last }

pub enum CtrlReq {
    /// A pane parser thread published new screen state.
    ///
    /// Carries nothing: the data itself travels through `PTY_DATA_READY` and
    /// the panes' own buffers. Its only job is to make the server loop's
    /// `recv_timeout` return NOW instead of at the end of its poll interval,
    /// so pty output reaches the render on the event rather than on a timer.
    /// See `wake_server_loop`.
    PtyWake,
    /// A client sent a request that was not a bare pointer sample.
    ///
    /// `window-size latest` must follow the client the user is actually
    /// using (tmux keeps the most recently active client at the head of
    /// `clients->latest`).  Without this, typing and clicking never
    /// refreshed the size choice, so a phone client that narrowed the
    /// window kept it narrow after the user went back to the desktop
    /// (only a real resize, `client-size`, ever updated it).
    ClientActivity(u64),
    NewWindow(Option<String>, Option<String>, bool, Option<String>, Option<String>, bool, Vec<(String, String)>, NewWindowPlacement, Option<mpsc::Sender<Result<(), String>>>),  // cmd, name, detached, start_dir, title (-T), empty (-E), env (-e, #489), placement (-t/-a/-b/-k/-S), outcome
    NewWindowPrint(Option<String>, Option<String>, bool, Option<String>, Option<String>, mpsc::Sender<String>, Option<String>, bool, Vec<(String, String)>, NewWindowPlacement),  // cmd, name, detached, start_dir, format, resp ("ERROR: ..." on failure), title (-T), empty (-E), env (-e, #489), placement
    SplitWindow(LayoutKind, Option<String>, bool, Option<String>, crate::pane::SplitPlacement, mpsc::Sender<String>, Option<String>, Vec<(String, String)>, bool),  // kind, cmd, detached, start_dir, placement (-l, -b, -f), error_resp, title (-T), env (-e, #489), zoom (-Z)
    SplitWindowPrint(LayoutKind, Option<String>, bool, Option<String>, crate::pane::SplitPlacement, Option<String>, mpsc::Sender<String>, Option<String>, Vec<(String, String)>, bool),  // kind, cmd, detached, start_dir, placement (-l, -b, -f), format, resp, title (-T), env (-e, #489), zoom (-Z)
    /// new-pane: create a floating pane over the active window's layout.
    /// Flags match tmux: `-X`/`-Y` position, `-x`/`-y` size, `-B` border,
    /// `-T` title, `-c` dir, `-d` detached, `-P` print (returns the pane id).
    NewFloat {
        command: String,
        /// -X x-position (top-left column); None = centre horizontally.
        x: Option<u16>,
        /// -Y y-position (top-left row); None = centre vertically.
        y: Option<u16>,
        /// -x width (outer, incl. border).
        w: Option<u16>,
        /// -y height (outer, incl. border).
        h: Option<u16>,
        border: String,
        title: Option<String>,
        start_dir: Option<String>,
        detached: bool,
        /// -E: create an empty pane (no command / process).
        empty: bool,
        /// -P: reply with the new pane id over `resp`.
        resp: Option<mpsc::Sender<String>>,
        /// -e environment for the new process and the -s/-S/-R styles.
        extra: FloatExtras,
    },
    KillPane,
    KillPaneById(usize),
    /// `kill-pane -a`: kill every OTHER pane of the target's window and keep
    /// the target (tmux cmd-kill-pane.c:72-93, cmd_kill_pane_all, #964).
    /// `None` is the active pane (after any temporary focus), `Some` a `%id`
    /// in any window, floats included.
    /// `filter` is `-f`: only the other panes it expands true for go.
    KillPanesExcept { pane: Option<usize>, filter: Option<String> },
    /// Capture a pane's plain text. Fields: resp, target pane id
    /// (`-t %N`, None = active pane), the `-N` / `-J` line flags.
    CapturePane(mpsc::Sender<String>, Option<usize>, crate::copy_mode::CaptureOpts),
    /// Capture a pane's text with ANSI SGR sequences. Fields: resp,
    /// start (-S), end (-E), target pane id (`-t %N`, None = active pane),
    /// the `-N` / `-J` line flags.
    CapturePaneStyled(mpsc::Sender<String>, Option<i32>, Option<i32>, Option<usize>, crate::copy_mode::CaptureOpts),
    FocusWindow(usize),
    /// Focus window by @N id lookup
    FocusWindowById(usize),
    /// Focus window by name lookup
    FocusWindowByName(String),
    FocusPane(usize),
    FocusPaneByIndex(usize),
    /// The whole `-t` of a `select-pane`, as ONE request (issue #691).
    ///
    /// The generic `-t` focus block used to send a permanent `FocusWindow` for
    /// the window part of a pane target and a `FocusPane`/`FocusPaneByIndex`
    /// for the pane part. `FocusWindow` names `after-select-window` in its
    /// hook slot and the pane requests name nothing, so `select-pane -t s:0.1`
    /// moved the active pane, fired `after-select-window` and never fired
    /// `after-select-pane`. tmux fires the command's OWN hook, once:
    /// cmd-select-pane.c:276 `cmdq_insert_hook(s, item, current,
    /// "after-select-pane")`, and cmd-select-pane.c:269 returns before it when
    /// the target pane is already active.
    ///
    /// `fire_hook` is false when a direction, `-l`, `-m`, `-M`, `-e` or `-d`
    /// flag follows in the same command: `CtrlReq::SelectPane` carries the
    /// operation then, and one command may fire its after hook only once
    /// (#690, tmux cmd-queue.c `cmdq_fire_command`).
    SelectPaneTarget {
        win: Option<usize>,
        win_is_id: bool,
        win_name: Option<String>,
        pane: Option<usize>,
        pane_is_id: bool,
        fire_hook: bool,
    },
    /// Resolve a generic -t target WITHOUT changing any focus (issue #545).
    /// Replies Err("can't find window/pane: X") when it does not exist, so the
    /// connection thread reports it and never runs the command, or Ok with
    /// the same target rewritten to stable ids (`TempTarget::is_resolved`),
    /// which the command's requests then carry in `CtrlReq::Targeted`.
    ValidateTarget {
        target: TempTarget,
        resp: mpsc::Sender<Result<TempTarget, String>>,
    },
    /// A bare `-t` name of a window or pane command, resolved on live state
    /// by tmux's rules (commands::resolve_in_server_target) to the `@id` /
    /// `%id` it names. `Err` is tmux's "can't find ..." and the command does
    /// not run; it never falls back to the current window.
    ResolveTarget {
        kind: crate::commands::InServerTarget,
        spec: String,
        resp: mpsc::Sender<Result<Option<String>, String>>,
    },
    /// A request together with the -t target it acts on.  The server loop
    /// resolves the target, focuses it, runs `inner` and restores the real
    /// focus in ONE step, so no other request (another client's command, a
    /// pane output wake) can run in between and nothing can redirect it.  If
    /// the target is gone by then, `inner` is dropped, never run elsewhere.
    ///
    /// This replaced `FocusTargetTemp`, a separate request that switched the
    /// focus and left it switched until "the next request that is not a temp
    /// focus", whoever sent it: under concurrency or a server stall that was
    /// routinely somebody else's request, and `send-keys -t s:0.1` typed
    /// into the active pane, `kill-pane -t s:0.2` killed pane 0.0, and
    /// `send-keys -N 3 -t s:0.1 x` sent one x to its target and two to the
    /// active pane even with nothing else running.  tmux resolves a command's
    /// target when the command fires (cmd-queue.c cmdq_fire_command, via
    /// cmd_find_target) and carries it in the command's own state.
    Targeted(TempTarget, Box<CtrlReq>),
    /// A request of a command a source job runs, with the file the command
    /// was read from. #{current_file} names that file while the server loop
    /// runs `inner`, and only then, as each command tmux parses from a file
    /// carries it (cfg.c:139 and :191). Wraps a `Targeted` when the command
    /// has a -t target.
    InFile(String, Box<CtrlReq>),
    /// A request of a connection that opened with `commands::NOHOOKS_LINE`:
    /// a command a hook ran, sent over TCP. The server loop runs `inner`
    /// with hooks off (tmux CMDQ_STATE_NOHOOKS), so no hook it would fire
    /// fires, and a line it sends on carries the header again. Outermost:
    /// wraps an `InFile` or a `Targeted`.
    NoHooks(Box<CtrlReq>),
    SessionInfo(mpsc::Sender<String>),
    /// `list-sessions -F <fmt>` — render the session row using a tmux format
    /// string. Drop-in compat with iTerm2 and other CC clients that always
    /// pass `-F` to get structured output.
    SessionInfoFormat(mpsc::Sender<String>, String),
    /// Capture a plain-text row range. Fields: resp, start (-S), end (-E),
    /// target pane id (`-t %N`, None = active pane), the `-N` / `-J` line
    /// flags.
    CapturePaneRange(mpsc::Sender<String>, Option<i32>, Option<i32>, Option<usize>, crate::copy_mode::CaptureOpts),
    /// `capture-pane -a`: the main screen the alternate screen covers, with
    /// the same -S/-E/-e/-N handling as the captures above. `None` when the
    /// pane is not on the alternate screen (issue #810).
    CapturePaneSaved {
        resp: mpsc::Sender<Option<String>>,
        start: Option<i32>,
        end: Option<i32>,
        pane_id: Option<usize>,
        styled: bool,
        opts: crate::copy_mode::CaptureOpts,
    },
    /// Client id, peer process id when known, and optional terminal feature report.
    ClientAttach(u64, Option<u32>, Option<TerminalFeatures>),
    ClientDetach(u64),
    DumpLayout(mpsc::Sender<String>),
    DumpState(mpsc::Sender<String>, bool, u64),  // (resp, allow_nc, client_id)
    SendText(String),
    SendKey(String),
    SendPaste(String),
    /// A whole parsed `paste-buffer`, run inside the server loop (issue #684).
    ///
    /// One request, not a buffer lookup followed by a separate send: the CLI
    /// dispatch's `-t` focus is spent by the first non-focus request the server
    /// handles, so splitting the command in two was what sent a `-t` paste to
    /// the active pane.  The reply carries tmux's error text ("no buffer x",
    /// "can't find window: x") or `None`.
    PasteBuffer(crate::commands::PasteBufferArgs, mpsc::Sender<Option<String>>),
    ZoomPane,
    PrefixBegin,
    PrefixEnd,
    CopyEnter,
    /// A `copy-mode` command with its flags: `-q` leaves the mode, `-H`
    /// hides the position indicator on a fresh entry, `-u` pages up (#704).
    CopyModeCmd(crate::copy_mode::CopyModeFlags),
    CopyMove(i16, i16),
    CopyAnchor,
    CopyYank,
    CopyRectToggle,
    ClientSize(u64, u16, u16),
    /// Issue #473: a client reporting its host terminal's colors (spec string
    /// in `HostColors::to_spec` form), gathered by querying the host terminal
    /// at attach time.
    HostColors(String),
    FocusPaneCmd(usize),
    FocusWindowCmd(usize),
    MouseDown(u64,u16,u16),
    MouseDownRight(u64,u16,u16),
    MouseDownMiddle(u64,u16,u16),
    MouseDrag(u64,u16,u16),
    MouseUp(u64,u16,u16),
    MouseUpRight(u64,u16,u16),
    MouseUpMiddle(u64,u16,u16),
    MouseMove(u64,u16,u16),
    ScrollUp(u64,u16, u16),
    ScrollDown(u64,u16, u16),
    /// Client-side semantic mouse event: pane-relative coordinates, targeted by pane ID.
    /// Fields: client_id, pane_id, sgr_button, col_0based, row_0based, press,
    /// replay. `replay` marks a press the client sends again for a gesture the
    /// server already saw go down (`pane-mouse ... R`, mouse-drag-enter-copy-mode
    /// anchoring its selection): it is not a new click (#1031).
    PaneMouse(u64, usize, u8, i16, i16, bool, bool),
    /// Client-side semantic scroll: targeted by pane ID.
    /// Fields: client_id, pane_id, up (true=up, false=down), pointer position as
    /// pane-relative 0-based (col, row).  The position is optional because older
    /// clients send `pane-scroll PANE up|down` with no coordinates; when it is
    /// absent the server falls back to the pane centre.
    /// pane-scroll: client, pane, up, pointer cell, tmux modifier mask
    /// (shift 4, meta 8, ctrl 16; 0 from an older client).
    PaneScroll(u64, usize, bool, Option<(i16, i16)>, u8),
    /// A horizontal wheel notch over a pane (#1036): client id, pane id,
    /// right (else left), pane relative position, tmux modifier mask.
    PaneHWheel(u64, usize, bool, Option<(i16, i16)>, u8),
    /// send-keys -M: forward the mouse event that triggered the running
    /// mouse binding to its pane (tmux cmd-send-keys.c).
    SendMouse(u64),
    /// A wheel notch over the status line: client, up, tmux modifier mask.
    StatusWheel(u64, bool, u8),
    /// A client routed mouse key with a user binding: client, key name,
    /// target (`%pane` / `:window`), col, row, SGR button.
    MouseKey(u64, String, String, i16, i16, u8),
    /// A mouse event on the status line, resolved by the client from the
    /// range under the pointer (#988).
    StatusMouse(u64, crate::window_ops::StatusMouse),
    /// An unbound root mouse key handed to the pane's program: client, pane,
    /// SGR button, col, row, press.
    MouseForward(u64, usize, u8, i16, i16, bool),
    /// Hand a normal-mode client-side drag selection off to server-side copy
    /// mode because the pointer crossed the pane's top edge — or, when the
    /// view is direct-scrolled (scroll-enter-copy-mode off, #193), its
    /// bottom edge (the selection must continue into scrollback).
    /// Fields: client_id, pane_id,
    /// anchor col, anchor row, current col, current row (pane-relative
    /// 0-based, may be out of range), rect (block) selection flag.
    CopyDragBegin(u64, usize, i16, i16, i16, i16, bool),
    /// Client-side semantic split resize: set sizes at a tree path.
    /// Fields: client_id, path, new sizes
    SplitSetSizes(u64, Vec<usize>, Vec<u16>),
    /// Client signals border drag is complete — trigger PTY resize.
    /// Fields: client_id
    SplitResizeDone(u64),
    NextWindow,
    PrevWindow,
    RenameWindow(String),
    ListWindows(mpsc::Sender<String>),
    ListWindowsTmux(mpsc::Sender<String>),
    ListWindowsFormat(mpsc::Sender<String>, String),
    /// `list-tree`, or `list-tree -F fmt` with each row's text (#1160).
    /// With a find-window, each pane also says whether it matches.
    ListTree(Option<String>, Option<crate::find_window::FindWindow>, mpsc::Sender<String>),
    /// Issue #257: simplified layout (split kind/sizes + pane ids)
    /// for a specific window, used for choose-tree preview rendering.
    WindowLayout(usize, mpsc::Sender<String>),
    /// Issue #257: fully styled layout or preview state for a specific window.
    WindowDump(usize, WindowDumpFormat, mpsc::Sender<String>),
    ToggleSync,
    SetPaneTitle(String),
    SetPaneStyle(String),
    /// select-pane -T/-P without activation (#592, tmux parity): applies
    /// title and/or style to the active pane in ONE request so the pair
    /// survives a single temp-focus window (restore fires after the first
    /// non-temp request, so two separate sends would mis-target the second).
    SetPaneAttrs { title: Option<String>, style: Option<String> },
    // send-keys arguments as SEPARATE tokens (#490): each token is either a
    // named key (Enter, C-c, Up, ...) matched in its entirety or literal
    // text typed verbatim with its whitespace intact. Never re-join and
    // re-split on whitespace — that collapsed runs of spaces inside quoted
    // arguments and stripped leading/trailing spaces.
    SendKeys(Vec<String>, bool),
    /// send-keys -H: hexadecimal operands already decoded to raw bytes,
    /// written to the pane verbatim.
    SendBytes(Vec<u8>),
    SendKeysX(String),  // send-keys -X copy-mode-command
    /// `send-keys -X [-N count] <command>` from a client. Like tmux
    /// (cmd-send-keys.c) it fails with "not in a mode" when the pane is not in
    /// copy mode, and `count` is the repeat the copy command takes
    /// (`wme->prefix`). `resp` carries that outcome back to a one-shot client.
    SendKeysXRun { cmd: String, count: usize, resp: Option<mpsc::Sender<Result<(), String>>> },
    SelectPane(String, bool),
    SelectWindow(usize),
    /// `select-window -t <spec>` where the spec is anything but a plain index:
    /// an `@id`, a window name, the `+N`/`-N` offsets or the `!`/`^`/`$` and
    /// `{last}`/`{start}`/`{end}`/`{next}`/`{previous}` symbols.
    ///
    /// tmux maps the braced spellings through `cmd_find_window_table`
    /// (cmd-find.c:51-58) and resolves the rest in
    /// `cmd_find_get_window_with_session` (cmd-find.c:364-457), which is the
    /// same resolver move-window and swap-window have used since issue #602.
    /// `select-window` simply never called it, so every symbolic form died on
    /// the CLI with `no server running on session '<ns>__+1'` (issue #693
    /// item 4).
    SelectWindowSpec {
        spec: String,
        /// The pane part of the target, only checked to exist in the window.
        pane: Option<String>,
        /// `-n`, `-p` or `-l`: the target is only checked, then the move is
        /// relative to the current window (cmd-select-window.c:109-129).
        relative: Option<RelativeWindow>,
        /// `-T`: a target that is already the current window selects the
        /// last window instead (cmd-select-window.c:131-138).
        toggle: bool,
        resp: mpsc::Sender<Result<(), String>>,
    },
    ListPanes(mpsc::Sender<String>),
    ListPanesFormat(mpsc::Sender<String>, String),
    ListAllPanes(mpsc::Sender<String>),
    ListAllPanesFormat(mpsc::Sender<String>, String),
    KillWindow,
    /// kill-window with an explicit window target. The server resolves the
    /// target itself and reports an unresolvable one as an error instead of
    /// killing whatever window happens to be active (tmux parity: tmux says
    /// "can't find window: X" and kills nothing). A pane in it names the
    /// window that holds it (#1218).
    KillWindowTarget {
        target: TempTarget,
        /// `-a`: kill every OTHER window and keep the target (tmux
        /// cmd-kill-window.c:85, cmd_kill_window_all). An empty target is
        /// the active window.
        all: bool,
        resp: mpsc::Sender<Result<(), String>>,
    },
    KillSession,
    HasSession(mpsc::Sender<bool>),
    RenameSession(String),
    /// Claim a warm server: rename session + send response so CLI knows it's done.
    /// Fields: session name, optional client CWD, optional client priority,
    /// optional path to the client's environment block, optional initial
    /// window name, response sender.
    ///
    /// The priority rides along for the same reason the CWD does (#608): a warm
    /// standby was spawned ahead of time, in an environment that predates the
    /// claiming client, so anything the user set in the shell they ran psmux
    /// from can only reach the already running process through the claim.
    ///
    /// The environment file is the general case of that same problem (#659):
    /// a cold spawned server inherits the client's whole environment block, so
    /// a claimed standby has to be handed it too or it stays poisoned for life.
    ///
    /// The window name is there for the third instance of the same rule (#674):
    /// `new-session -n NAME` names the initial window and disables
    /// automatic-rename for it before the session exists, so applying it inside
    /// this claim, before the OK, is the only way the warm path can match the
    /// cold one. A follow up `rename-window` was observably not equivalent: it
    /// left the session visible under the standby's pool name, and lost the
    /// name entirely whenever that second request did not land.
    ClaimSession(String, Option<String>, Option<String>, Option<String>, Option<String>, Option<Vec<u8>>, (Option<u16>, Option<u16>, bool), mpsc::Sender<String>),
    /// `claim-prepare`: a `start-server` with a command list loads the
    /// config on its standby before the list runs, as tmux's server does at
    /// start, so the claim that follows keeps what the list set (#1147).
    ClaimPrepare(Option<Vec<u8>>, mpsc::Sender<String>),
    SwapPane(String),
    /// swap-pane `-s <src>` `-t <dst>`: swap the two panes named by the RAW
    /// target specs (issues #442 and #689).  `src` of None is tmux's default
    /// source, the current pane.  Both specs are resolved session wide, so
    /// either may name a pane in another window (cmd-swap-pane.c:38, :39,
    /// CMD_FIND_PANE) — they used to be pre-resolved pane indexes looked up in
    /// the ACTIVE window alone, which made a cross window swap resolve to the
    /// same pane twice and do nothing at exit 0.  `detach` is `-d`: the panes
    /// still trade places but neither window changes its active pane.
    SwapPaneSrcDst { src: Option<String>, dst: String, detach: bool, resp: mpsc::Sender<Result<(), String>> },
    /// swap-pane -t <token>: swap the active pane with the pane at a layout
    /// position token (e.g. `{top-right}`).  Layout-independent.
    SwapPanePosition(String),
    ResizePane(String, u16),
    SetBuffer(String),
    /// Set a named buffer: (name, content). It replaces any buffer of that
    /// name, automatic or named.
    SetNamedBuffer(String, String),
    /// `set-buffer -a -b name`: append to the buffer of that name, or make it.
    AppendNamedBuffer(String, String),
    /// A whole parsed `set-buffer` (-a, -b, -n, -t, -w and the data), run by
    /// commands::run_set_buffer_args; the reply is tmux's error, if any
    /// (#813).
    SetBufferCmd(crate::commands::SetBufferArgs, mpsc::Sender<Result<(), String>>),
    /// Control mode `delete-buffer [-b name]`, run by
    /// commands::run_delete_buffer (#813).
    DeleteBufferCmd(Option<String>, mpsc::Sender<Result<(), String>>),
    ListBuffers(mpsc::Sender<String>),
    ListBuffersFormat(mpsc::Sender<String>, String),
    ShowBuffer(mpsc::Sender<String>),
    /// Show a buffer by name, automatic or named. `None` means no buffer has
    /// that name (issue #264: lets callers tell "no buffer" from "empty").
    ShowNamedBuffer(mpsc::Sender<Option<String>>, String),
    DeleteBuffer,
    DeleteBufferAt(usize),
    /// Delete a buffer by name; the reply, when asked for, says whether one
    /// was found.
    DeleteNamedBuffer(String, Option<mpsc::Sender<bool>>),
    /// Paste into the active pane the buffer of this name, or else the
    /// automatic buffer at this index (the chooser's older wire form).
    PasteBufferAt(Option<String>, usize),
    DisplayMessage(mpsc::Sender<String>, String, Option<usize>, bool, Option<u64>, Option<ClientSel>, DisplayFlags),  // resp, format, target_pane_idx, set_status_bar, duration_override_ms, -c client, -l/-N
    /// Like DisplayMessage but resolves -t %N pane ID instead of position. (Issue #332.)
    DisplayMessageById(mpsc::Sender<String>, String, usize, bool, Option<u64>, Option<ClientSel>, DisplayFlags),  // resp, format, pane_id, set_status_bar, duration_override_ms, -c client, -l/-N
    /// `last-window` / `select-window -l`.  With no last window tmux fails
    /// with `no last window` at exit 1 (cmd-select-window.c:118-120); the
    /// reply carries that to a CLI or control caller (None: nobody waits).
    LastWindow {
        resp: Option<mpsc::Sender<Result<(), String>>>,
    },
    /// `last-pane` / `select-pane -l`.
    ///
    /// tmux's cmd-select-pane.c:166-177 takes the window's last pane, falls
    /// back to the sibling when the window has exactly two panes and neither
    /// was ever visited, and otherwise fails with `no last pane` at exit 1.
    /// psmux exited 0 in silence for both of those (issue #693 item 5), so the
    /// reply channel carries tmux's diagnostic.
    LastPane {
        resp: mpsc::Sender<Result<(), String>>,
    },
    /// `select-pane -d` (`off` true) / `select-pane -e` (`off` false): set or
    /// clear [`Pane::input_off`] on the pane `target` names (None: the active
    /// pane), and with `last` on that window's last pane instead
    /// (`select-pane -l -d/-e`).  See `server::set_pane_input_off`.
    ///
    /// The target travels INSIDE the request rather than as a
    /// `CtrlReq::Targeted` wrapper on purpose: the temporary focus a wrapper
    /// applies moves the target WINDOW's active pane and only the real active
    /// window's is put back, so `select-pane -d -t %N` for a pane in another
    /// window would have changed which pane that window shows as active.
    /// tmux's cmd-select-pane.c flips `PANE_INPUTOFF`, redraws borders and
    /// status, and returns: the active pane, zoom, last pane and MRU stay as
    /// they were, and the `after-select-pane` hook (cmd-select-pane.c:276) is
    /// never reached.  `resp` carries tmux's error (`no last pane`, or a
    /// target that vanished after validation) to a one-shot caller.
    SetPaneInputOff {
        target: Option<TempTarget>,
        off: bool,
        last: bool,
        resp: Option<mpsc::Sender<Result<(), String>>>,
    },
    /// `rotate-window`. The flag is tmux's `-U` (its default): true moves the
    /// first pane to the last cell, false is `-D`.
    RotateWindow(bool),
    DisplayPanes,
    DisplayPaneSelect(usize),
    /// break-pane: move one pane into a window of its own.  Carries the whole
    /// tmux flag set (`abdPF:n:s:t:`, cmd-break-pane.c:37); it used to carry
    /// nothing at all, so `-d` was ignored and `-s` silently broke the ACTIVE
    /// pane (issue #689).  `print` is Some(format) for `-P` (the `-F` template,
    /// or tmux's BREAK_PANE_TEMPLATE).  The reply is the `-P` text, or the
    /// error tmux would print.
    BreakPaneReq {
        req: crate::window_ops::BreakPaneRequest,
        print: Option<String>,
        resp: mpsc::Sender<Result<String, String>>,
    },
    /// join-pane: move a pane from source window into target window as a split.
    /// Fields: src_win (window index), src_pane (positional pane index), target_win,
    /// target_pane, horizontal (true = -h side-by-side, false = -v stacked),
    /// detach (`-d`: graft the pane but do NOT switch to the target window,
    /// cmd-join-pane.c:515 to 521; it used to be parsed nowhere, so join-pane
    /// always switched).
    JoinPane {
        /// The raw `-s` spec, kept for its session half: a source in another
        /// session is refused instead of read as a window of this one.
        src_raw: Option<String>,
        /// `-s`: window and pane, a `%id` pane included (it used to be read
        /// as a pane INDEX of the active window).
        src: TempTarget,
        /// `-t`: window and pane, a `%id` pane included.
        dst: TempTarget,
        horizontal: bool,
        detach: bool,
        /// `-b`: the moved pane goes left of / above the target (#725).
        before: bool,
        /// Err is tmux's message (`can't join a pane to its own window`,
        /// `can't find pane: %N`), printed by the CLI at exit 1.
        resp: mpsc::Sender<Result<(), String>>,
        /// move-pane: the source may already be in the target window
        /// ("like join-pane but allows the same window", tmux CHANGES 1.7).
        same_window: bool,
        /// -l size (cells, or a share of the target pane with the flag set).
        size: Option<(u16, bool)>,
    },
    /// respawn-pane. Fields: optional workdir (-c), kill flag (-k), command
    /// (`--`/positional shell-command), empty (-E), and the per-request reply.
    ///
    /// The reply channel exists because every way this can fail is ROUTINE and
    /// user-caused (`pane ... still active` without -k, a bad `-c` directory, a
    /// command that will not spawn). Those used to travel out of the server
    /// event loop on a `?` and terminate the whole server — every window and
    /// pane destroyed — while the client still exited 0 with empty output.
    /// tmux answers `respawn pane failed: <cause>` at exit 1 and keeps running.
    /// Fields: workdir (-c), kill (-k), command, empty (-E), reply, and the
    /// `-e KEY=VALUE` pairs for the new process (#708).
    RespawnPane(Option<String>, bool, Option<String>, bool, mpsc::Sender<Result<(), String>>, Vec<(String, String)>),
    /// set-option -p (issue #580, #728): pane-scoped option. `target` is the
    /// raw -t pane ("" = active pane); `resp` gets "" on success and
    /// "ERROR: ..." otherwise. Any `@name` user option is stored on the pane
    /// (#728); a catalog name psmux does not keep per pane is refused loudly
    /// instead of stored as a silent no-op.
    SetPaneOption {
        target: String,
        option: String,
        value: String,
        unset: bool,
        append: bool,
        only_if_unset: bool,
        quiet: bool,
        resp: mpsc::Sender<String>,
    },
    BindKey(String, String, String, bool, Option<String>),  // table, key, command, repeat, -N note
    /// key, optional table (None = prefix), and a reply for the prompt and
    /// the CLI: tmux's "table %s doesn't exist" for a table that is none
    /// (cmd-unbind-key.c), Ok otherwise.
    UnbindKey(String, Option<String>, Option<mpsc::Sender<Result<(), String>>>),
    UnbindAll,
    UnbindAllInTable(String),
    ListKeys(mpsc::Sender<String>),
    /// list-keys -N: (reply, -T table, -a, key filter).
    ListKeyNotes(mpsc::Sender<String>, Option<String>, bool, Option<String>),
    SetOption(String, String),
    SetOptionQuiet(String, String, bool),  // set-option with quiet flag
    SetOptionUnset(String),  // set-option -u
    SetOptionAppend(String, String),  // set-option -a
    /// `set-option -o`: apply only when the option is not already set.
    ///
    /// The third field is an OPTIONAL reply channel. tmux fails a `-o` on an
    /// option that is already set (`already set: <name>`, exit 1) and only
    /// swallows it under `-q`, so a caller that wants that answer passes a
    /// channel and gets `""` on success or `ERROR: already set: <name>` on the
    /// refusal. `-q` callers pass `None` and the request stays fire and
    /// forget, which is what every caller used to do unconditionally: the
    /// refusal was invisible on every route (#619 follow up).
    SetOptionOnlyIfUnset(String, String, Option<mpsc::Sender<String>>),  // set-option -o
    SetOptionToggle(String),  // set-option <bool-option> with no value (#535)
    /// Per-window `window-size` override; None unsets the local value.
    SetWindowSize(Option<String>),
    /// `set-option [-u|-a|-o|-q] <session option> [value]` without `-g` (#803):
    /// the session's own table, not the global one. An empty `value` with no
    /// `-u`/`-a` toggles a boolean. Replies `""` or `ERROR: ...`.
    SetSessionOption {
        option: String,
        value: String,
        unset: bool,
        append: bool,
        only_if_unset: bool,
        quiet: bool,
        resp: mpsc::Sender<String>,
    },
    /// `set-option [-u|-a|-o|-q] @name [value]` for the server table (`-s`)
    /// or the session's own (no scope flag) (#1153). A `-g` write stays with
    /// the `SetOption*` requests. Replies `""` or `ERROR: ...`.
    SetUserOption {
        scope: crate::server::options::UserOptionScope,
        option: String,
        value: String,
        unset: bool,
        append: bool,
        only_if_unset: bool,
        quiet: bool,
        resp: mpsc::Sender<String>,
    },
    /// The user option lines of a `show-options` listing, for one table, and
    /// whether `-v` asked for the values alone.
    UserOptionListing(mpsc::Sender<String>, crate::server::options::UserOptionTable, bool),
    /// `show-options` with `-F`, `-p`, `-H` or a hook's name: the finished
    /// lines, or `ERROR: ...`.
    ShowOptionsFormat(Box<crate::server::show_format::ShowRequest>, mpsc::Sender<String>),
    /// `show-options [-g] [-A] <session option>` (#803): the value of one
    /// table (the global one with `-g`, else the session's resolved value) and
    /// whether the session inherits it.
    SessionOptionQuery(mpsc::Sender<(String, bool)>, String, bool),
    /// Rewrite a `show-options` listing for `-g` (global values) or `-A`
    /// (`*` on every session option the session inherits) (#803).
    ScopeSessionListing(mpsc::Sender<String>, String, bool, bool),
    /// `set-option -w [-u|-a|-o] [-t <window>] <name> [value]` (#648).
    ///
    /// `target` is the RAW `-t` string so the server can resolve a window by
    /// name (`s:zero`), by index (`s:1`), by id (`@3`) or by any of tmux's
    /// symbolic spellings. The old window path carried a pre-parsed index and
    /// dropped the name form entirely, which is why the reporter's
    /// `-t "s:zero"` silently acted on the ACTIVE window. Empty means "the
    /// window the client is looking at".
    SetWindowOption {
        target: String,
        option: String,
        value: String,
        unset: bool,
        append: bool,
        only_if_unset: bool,
        quiet: bool,
        resp: mpsc::Sender<String>,
    },
    ShowOptions(mpsc::Sender<String>),
    ShowWindowOptions(mpsc::Sender<String>),
    /// `show-options -w [-A] [-g] [-t <window>]`: the window option listing for
    /// one resolved window.
    ///
    /// The third field says WHICH table to print, the question tmux answers in
    /// `options_scope_from_flags` plus `cmd_show_options_all`: the window's own
    /// values, those plus every inherited value with a `*` marker (`-A`), or the
    /// global window table (`-g`). It used to be a bare "mark inherited" bool,
    /// so `-g` was dropped on the floor and a plain `-w` printed every name
    /// including the ones the window does not own (#648, #655).
    ShowWindowOptionsFor(mpsc::Sender<String>, String, crate::server::options::WindowListing),
    /// `(path, done)`: `done` answers once the file and its commands have run,
    /// which is how a one-shot `source-file` knows when to answer (#734 follow
    /// up). With commands to run, the source job answers it (issue #842).
    SourceFile(String, Option<mpsc::Sender<SourceOutcome>>),
    /// A config line a source job kept, parsed now on the server loop with its
    /// file and line (issue #842, config::replay_deferred_line).
    SourceReplay(DeferredConfigLine, mpsc::Sender<SourceReplayResult>),
    /// A run of config lines a source job kept with no command between them,
    /// parsed one after another in one turn of the server loop, so no frame
    /// shows the state halfway through the run (#1164). The loop stops after
    /// a line that kept lines of its own, which must run before the rest, and
    /// answers with the results so far and the lines it did not reach.
    SourceReplayRun(Vec<DeferredConfigLine>, mpsc::Sender<SourceReplayRunResult>),
    /// A source job has run its last line: its warnings, and the answer for
    /// the client that ran `source-file`, if that client waits.
    SourceJobDone {
        /// Every warning of the source: the parse's, then the job's own.
        warnings: Vec<String>,
        /// Where the job's own warnings start in `warnings`. The parse's are
        /// in `config_warnings` already.
        new_from: usize,
        outcome: SourceOutcome,
        waiter: Option<mpsc::Sender<SourceOutcome>>,
    },
    /// Expand `#{...}` format variables against the live server state and send
    /// the result back: `(format_string, reply)`.
    ///
    /// Connection threads parse commands without access to `AppState` (it is an
    /// owned local of the server loop, not shared behind a lock), so anything
    /// they need format-expanded has to make this round trip. `run-shell` is the
    /// motivating caller: its command was never expanded at all, so a bind like
    /// `run-shell "helper --path '#{pane_current_path}'"` handed the helper that
    /// literal string.
    ExpandFormat(String, mpsc::Sender<String>),
    /// Expand a format with no session, window or pane, as tmux does for a
    /// CMD_FIND_CANFAIL command whose -t named nothing (issue #793 follow
    /// up). Server variables and options still resolve.
    ExpandFormatNoTarget(String, mpsc::Sender<String>),
    /// move-window. `src`/`dst` are RAW tmux target specs, resolved on the
    /// server against the live window list by `AppState::resolve_window_spec`.
    ///
    /// It used to carry only the destination as a plain number, so `-s` had
    /// nowhere to go and the handler always moved the ACTIVE window; `-t +1`
    /// arrived as the unsigned 1; and there was no reply channel, so every
    /// refusal (`index in use`, unknown source) exited 0 (issue #602).
    MoveWindow {
        src: Option<String>,
        dst: Option<String>,
        /// -d: leave the current window alone instead of selecting the moved one.
        detach: bool,
        /// -k: kill whatever window already holds the destination index.
        kill: bool,
        /// -r: renumber the session's windows contiguously (ignores src/dst).
        renumber: bool,
        /// -a / -b: insert after / before the destination instead of at it.
        after: bool,
        before: bool,
        resp: mpsc::Sender<Result<(), String>>,
    },
    /// swap-window. `src` (`-s`, default the current window) and `dst` (`-t`)
    /// are RAW tmux target specs. #559: the reply reports "can't find window: N"
    /// when either side does not resolve, so swap-window can exit 1 instead of
    /// silently no-opping (tmux parity).
    SwapWindow {
        src: Option<String>,
        dst: String,
        /// -d. tmux's swap-window selects the destination index only WITH -d
        /// (cmd-swap-window.c `if (args_has(args, 'd'))`); without it the
        /// current window number does not move.
        detach: bool,
        resp: mpsc::Sender<Result<(), String>>,
    },
    /// `link-window`. `src` (`-s`, default the current window) and `dst`
    /// (`-t`) are RAW tmux target specs, the way `MoveWindow`'s and
    /// `SwapWindow`'s are.
    ///
    /// The `-s` parser used to be `w[1].trim_start_matches(':').parse()`, which
    /// cannot read a session qualified source, and the `-t` never reached the
    /// arm at all because `without_outer_target` stripped it and the generic
    /// temp focus then refused a destination index that no window holds yet
    /// (issue #693 item 1). In tmux that `-t` is `CMD_FIND_WINDOW_INDEX`
    /// (cmd-move-window.c:83, shared by move-window and link-window), so it
    /// need not exist, exactly like break-pane's.
    LinkWindowReq {
        src: Option<String>,
        dst: Option<String>,
        /// `-d`: do not select the linked window (tmux passes `!dflag` to
        /// `server_link_window` as its select flag, cmd-move-window.c:103).
        detach: bool,
        /// `-k`: kill the window already holding the destination index.
        kill: bool,
        /// `-a` / `-b`: land after / before the destination
        /// (`winlink_shuffle_up`, cmd-move-window.c:94-101).
        after: bool,
        before: bool,
        resp: mpsc::Sender<Result<(), String>>,
    },
    /// `unlink-window`. `target` is the RAW `-t` spec, or None for the current
    /// window (tmux's `.target = { 't', CMD_FIND_WINDOW, 0 }`,
    /// cmd-kill-window.c:54, and the unlink branch at :75-83 acts on
    /// `target->wl`).
    ///
    /// It used to carry nothing and always removed `app.active_idx`; the only
    /// reason a `-t` looked honoured was the generic temp focus moving the
    /// active window to the target first (issue #693 item 2).
    UnlinkWindowReq {
        target: Option<String>,
        resp: mpsc::Sender<Result<(), String>>,
    },
    FindWindow(mpsc::Sender<String>, crate::find_window::FindWindow),
    /// Extract a pane and start I/O forwarding for cross-session transfer.
    /// Fields: the source window and pane (None: the active one; a window
    /// that does not exist or a pane index past the end answers `ERR`),
    /// response channel.
    /// Response: "FORWARD <id> <port> <pid> <title> <rows> <cols> <screen_b64_len>\n<screen_b64>"
    PaneForwardExtract(TempTarget, mpsc::Sender<String>),
    /// Inject a proxy pane from a cross-session transfer.
    /// Fields: source_session, source_addr, source_key, forward_id, fwd_port,
    ///         pid, title, rows, cols, screen_b64, target_window, target_pane, horizontal
    PaneForwardInject {
        source_session: String,
        source_addr: String,
        source_key: String,
        forward_id: u64,
        fwd_port: u16,
        pid: u32,
        title: String,
        rows: u16,
        cols: u16,
        screen_b64: String,
        /// The target window and pane (None everywhere: the active pane).
        target: TempTarget,
        horizontal: bool,
        /// `ERR <message>` when the target does not resolve; the pane is not
        /// grafted anywhere else.
        resp: mpsc::Sender<Result<(), String>>,
    },
    /// Resize a forwarded pane's real PTY. Fields: forward_id, rows, cols.
    PaneForwardResize(u64, u16, u16),
    /// Query child status of a forwarded pane. Fields: forward_id, response channel.
    PaneForwardStatus(u64, mpsc::Sender<String>),
    /// Kill a forwarded pane's child process. Fields: forward_id.
    PaneForwardKill(u64),
    /// pipe-pane. Fields: command, -I (stdin), -O (stdout), -o (toggle),
    /// optional response channel. The handler answers "" on acceptance and
    /// "ERROR: ..." when a direct file sink cannot be opened, so the
    /// one-shot CLI can exit non-zero instead of recording a dead pipe with
    /// rc 0 (same shape as #559/#566). Shell-sink spawns are answered
    /// BEFORE spawning (CreateProcess can stall on a cold AV scan); their
    /// failures are reported on the status bar and never recorded.
    PipePane(String, bool, bool, bool, Option<mpsc::Sender<String>>),
    /// select-layout: the layout name or string, and where to send why a
    /// string was refused ("" when it was applied), tmux's
    /// `<cause>: <layout>` (#1142).
    SelectLayout(String, Option<mpsc::Sender<String>>),
    NextLayout,
    ListClients(mpsc::Sender<String>),
    /// `list-clients -F <format> [-f <filter>]` (issue #724).
    ListClientsFormat(mpsc::Sender<String>, String, Option<String>),
    /// `attach -r` / `client-flags read-only`: (client id, read only).
    SetClientReadonly(u64, bool),
    /// `refresh-client -f [!]ignore-size`: (client id, ignore size) (#825).
    SetClientIgnoreSize(u64, bool),
    /// focus-in / focus-out from one attached client: (client id, focused).
    SetClientFocus(u64, bool),
    ForceDetachClient(u64),
    /// detach-client -t <tty>: force-detach a client by tty_name (e.g. "/dev/pts/2").
    /// `kill_parent` is the tmux `-P` flag: also tell the client to kill its parent
    /// shell before exiting (issue #275).
    ForceDetachClientByTty(String, bool),
    /// detach-client -a (or no-flag CLI invocation): detach every attached client
    /// of THIS session except the one whose ID is given.  Pass `u64::MAX` from the
    /// CLI one-shot path (no "current" client to exclude).  `kill_parent` honors
    /// the tmux `-P` flag for force-detached clients.  The `Option<String>` is
    /// the client `-t` names, which is kept too (`detach-client -a -t X`).
    DetachAllOtherClients(u64, Option<String>, bool),
    /// detach-client -s <session> (where session matches THIS server) or
    /// `psmux detach-client` from CLI: detach every attached client of this session.
    /// `kill_parent` honors the tmux `-P` flag.
    DetachAllClients(bool),
    /// Record, on the given client's registry entry, the session it arrived
    /// FROM (issue #566). Sent by the attach handshake when the client has a
    /// previous session, so `switch-client -l` and `#{client_last_session}`
    /// can answer per client instead of from a machine-wide file.
    SetClientLastSession(u64, String),
    /// switch-client -t <target> / -n / -p / -l: switch the attached client to another session.
    /// The String carries the resolved target session name (or "" for -n/-p/-l to be
    /// resolved server-side), and the second field carries the flag: 't', 'n', 'p', or 'l'.
    ///
    /// The optional channel reports "OK" or "ERROR <reason>" so a one-shot CLI
    /// caller can exit non-zero. Without it, `-l`/`-n`/`-p` were dispatched
    /// fire-and-forget and their only failure report was a TUI status line that
    /// a CLI caller never sees, so "switched", "did nothing" and "switched
    /// somewhere unintended" were all exit 0 with empty output (issue #566).
    /// `None` is for in-process callers that have no one to answer.
    SwitchClient(String, char, Option<mpsc::Sender<String>>),
    /// `switch-client -t <target>` where the target is a full
    /// `session:window.pane` / `@window` / `%pane` spec (#483). The server loop
    /// switches the client's session AND selects the addressed window/pane,
    /// validates the target exists, and reports "OK" or "ERROR <reason>" back on
    /// the channel so the CLI can exit non-zero on an unresolvable target.
    SwitchClientTarget(String, mpsc::Sender<String>),
    LockClient,
    RefreshClient,
    /// `refresh-client -B name:what:format` subscription management.
    ControlSubscribe {
        client_id: u64,
        name: String,
        target: String,
        format: String,
    },
    /// `refresh-client -B name:` remove subscription.
    ControlUnsubscribe {
        client_id: u64,
        name: String,
    },
    /// `refresh-client -f pause-after[=N]` (Some(seconds); bare pause-after
    /// is Some(0) like tmux) or `!pause-after` / `no-pause` (None).
    ControlSetPauseAfter {
        client_id: u64,
        pause_after_secs: Option<u64>,
    },
    /// `refresh-client -A '%N:pause'` pause a pane's output for this client.
    /// `reply` is true when a `%pause` line is due.
    ControlPausePane {
        client_id: u64,
        pane_id: usize,
        reply: mpsc::Sender<bool>,
    },
    /// `refresh-client -A '%N:continue'` resume paused pane output.
    /// `reply` is true when a `%continue` line is due.
    ControlContinuePane {
        client_id: u64,
        pane_id: usize,
        reply: mpsc::Sender<bool>,
    },
    SuspendClient,
    CopyModePageUp,
    /// `clear-history`; true with `-H`, which also forgets the hyperlinks.
    ClearHistory(bool),
    /// `send-keys -R`: reset the target pane's terminal state as RIS does
    /// (tmux colour_palette_clear plus input_reset(wp->ictx, 1)), sending
    /// the program nothing.
    ResetPaneTerminal,
    /// TEST ONLY: sleep the server loop this many milliseconds.  Sent by the
    /// hidden `debug-stall <ms>` wire command, which the connection thread
    /// accepts only when the server was started with
    /// `PSMUX_TEST_STALL_HOOK=1` (see server::connection), so it is inert in
    /// normal use.  It lets tests\test_stalled_server_target_routing.ps1
    /// reproduce a long server stall deterministically.
    DebugStall(u64),
    SaveBuffer(String),
    LoadBuffer(String),
    /// A parsed and validated `set-environment` (value already `-F` expanded).
    SetEnvironment(crate::environ::SetEnvArgs),
    /// The attaching client's environment (`client-environ`), consumed by the
    /// ClientAttach that follows it for update-environment (#775).
    ClientEnviron(Vec<(String, String)>),
    /// A parsed `show-environment`: the listing, or tmux's error text.
    ShowEnvironment(crate::environ::ShowEnvArgs, mpsc::Sender<Result<String, String>>),
    SetHook(String, String),
    AppendHook(String, String),
    ShowHooks(Vec<String>, mpsc::Sender<String>),
    RemoveHook(String),
    /// End THIS server only. What a one-shot CLI connection asks for: the CLI
    /// has already worked out the scope and is fanning the request out itself,
    /// so a server that fanned out again would recurse.
    KillServer,
    /// `kill-server` typed by an ATTACHED client: end every server on this
    /// client's socket — its `-L` namespace, or the default one — and then this
    /// one. `true` is `-a`, the psmux-only sweep of every namespace (#649).
    KillServerScoped(bool),
    /// A wait-for request and the waiter its connection sleeps on.
    WaitFor(String, WaitForOp, std::sync::Arc<crate::server::wait_for::Waiter>),
    DisplayMenu(String, Option<i16>, Option<i16>),
    DisplayMenuDirect(Menu),
    /// Parsed `display-popup` arguments, and for a command line, where its
    /// reply goes: the exit status of the popup's command once the popup has
    /// closed, or nothing at once when it does not wait.
    DisplayPopup(crate::popup::DisplayPopupArgs, Option<std::sync::mpsc::Sender<String>>),
    /// `confirm-before`'s flags, the command it guards, and where to say
    /// `ERROR: no current client` when no client is attached to show it.
    ConfirmBefore(crate::confirm::ConfirmSpec, String, Option<mpsc::Sender<String>>),
    ClockMode,
    ResizePaneAbsolute(String, u16),
    ResizePanePercent(String, u8), // axis, percentage (0-100)
    ShowOptionValue(mpsc::Sender<String>, String),
    /// `show-options` text for pane-colours (#980): the table `scope` names
    /// for the `-t` target, with `-A` (`inherited`) and `-v`
    /// (`values_only`).
    ShowPaneColours {
        resp: mpsc::Sender<String>,
        option: String,
        scope: crate::pane_colours::Scope,
        target: String,
        inherited: bool,
        values_only: bool,
    },
    /// `show-options` text for an array option the server stores
    /// (terminal-overrides), the bare name or `name[N]`, and whether `-v`
    /// asked for the values alone. The connection thread cannot print it from
    /// the joined value, which loses each element's index. The last two are
    /// `-g` and `-A` for a session array option (update-environment, #803):
    /// read the global array, and mark what the session inherits with `*`.
    ShowArrayOption(mpsc::Sender<String>, String, bool, bool, bool),
    /// Read a window-scoped option value. The third field is the RAW `-t`
    /// target so the server resolves `s:zero`, `s:1`, `@3` and tmux's
    /// symbolic window spellings alike; empty means the active window.
    /// Required so per-window values — `automatic-rename` (implicitly off for
    /// `-n NAME` windows, #266) and every option in the window's own store
    /// (#648) — are reported instead of the global one.
    ShowWindowOptionValue(mpsc::Sender<String>, String, String),
    /// Look up one user option (`@name`) in the table `show-options` picked,
    /// answering whether it is SET (an empty value is set) and whether the
    /// value was inherited, so `show @unset` can say "invalid option" like
    /// tmux. Fields: reply, name, raw `-t` target, table.
    UserOptionLookup(
        mpsc::Sender<Option<(String, bool)>>,
        String,
        String,
        crate::server::options::UserOptionTable,
    ),
    ChooseBuffer(mpsc::Sender<String>),
    ServerInfo(mpsc::Sender<String>),
    SendPrefix,
    PrevLayout,
    /// `switch-client -T <table>`. The optional reply channel carries tmux's
    /// "table %s doesn't exist" so a one-shot CLI caller can exit non-zero
    /// (issue #640); the attached client sends its own latch updates over the
    /// persistent connection and passes `None`.
    SwitchClientTable(String, Option<mpsc::Sender<String>>),
    ListCommands(Vec<String>, mpsc::Sender<String>),
    ResizeWindow(
        crate::resize_window::ResizeWindowRequest,
        mpsc::Sender<Result<(), String>>,
    ),
    /// Control-mode client viewport update from `refresh-client -C`.
    /// `window_id = None` changes the default; a per-window `size = None`
    /// clears that override.
    ControlClientResize {
        client_id: u64,
        window_id: Option<usize>,
        size: Option<(u16, u16)>,
    },
    /// respawn-window. Fields: optional workdir (-c), `-k` (without it a
    /// window with a live pane is refused, tmux spawn.c "window s:i still
    /// active"), optional shell-command operand, per-request reply. Shares `respawn_active_pane` with
    /// `RespawnPane` and therefore shared its server-killing `?`; the spawn
    /// failures (bad `-c`, unspawnable command) are routine and belong to the
    /// requesting client. tmux: `respawn window failed: <cause>`, exit 1.
    /// The last field is the `-e KEY=VALUE` environment (#708).
    RespawnWindow(Option<String>, bool, Option<String>, mpsc::Sender<Result<(), String>>, Vec<(String, String)>),
    FocusIn,
    FocusOut,
    /// `command-prompt <args>` from the command line (#789 follow up): open
    /// it on an attached client. The bool is "wait": the reply then comes
    /// only when the prompt closes. An error is replied as `ERROR: <msg>`.
    CommandPrompt(String, bool, mpsc::Sender<String>),
    /// A client reports that the prompt of request `<id>` closed.
    PromptDone(u64),
    /// The warnings THIS server recorded while loading its config, framed by
    /// `server::config_warnings_reply`. Answered by the main loop, so it is
    /// never answered before the config is loaded (#706).
    ConfigWarnings(mpsc::Sender<String>),
    /// Forward raw bytes to the popup PTY (base64-decoded by connection handler)
    PopupInput(Vec<u8>),
    /// Close the current overlay (popup, menu, confirm, etc.)
    OverlayClose,
    /// Respond to confirm-before prompt (true = yes, false = no)
    ConfirmRespond(bool),
    /// Select a menu item by index
    MenuSelect(usize),
    /// Navigate menu up/down (delta: -1 = up, +1 = down)
    MenuNavigate(i32),
    /// Show static text in a popup overlay (title, content).
    /// Used by the persistent client command prompt for list-* commands.
    ShowTextPopup(String, String),
    /// Open a client chooser (prefix+w's tree or prefix+s's session list) for
    /// a choose-tree that came from the CLI, on the client switch-client
    /// would pick.
    /// The chooser, its template (#912) and its -F row format (#1160).
    /// And whether every window opens expanded (plain choose-tree).
    OpenChooser(crate::choose_tree::ChooserKind, Option<String>, Option<String>, bool),
    /// Set status bar message (fire-and-forget, no response channel needed).
    StatusMessage(String),
    /// Clear the command prompt history.
    ClearPromptHistory,
    /// Show the command prompt history in a popup.
    ShowPromptHistory(bool),
    /// Register a control mode client.
    ControlRegister {
        client_id: u64,
        echo: bool,
        notif_tx: mpsc::Sender<ControlNotification>,
        /// The control client's process id, read from the connection (#724).
        pid: Option<u32>,
        /// Output gate shared with the connection's writer thread (#826).
        output_gate: Arc<crate::control::ControlOutputGate>,
    },
    /// Deregister a control mode client.
    ControlDeregister {
        client_id: u64,
    },
    /// Open customize-mode (interactive options editor)
    CustomizeMode,
    /// Navigate customize-mode (delta: -1 = up, +1 = down)
    CustomizeNavigate(i32),
    /// Begin editing the selected option in customize-mode
    CustomizeEdit,
    /// Replace the value being edited in customize-mode. Clients send
    /// `CustomizeEditKey` and `CustomizeEditText` instead; older ones this.
    CustomizeEditUpdate(String),
    /// A key at the open customize-mode prompt, by name (`C-a`, `Enter`)
    CustomizeEditKey(String),
    /// Characters typed at the open customize-mode prompt
    CustomizeEditText(String),
    /// A paste at the open customize-mode prompt
    CustomizeEditPaste(String),
    /// Enter at the open customize-mode prompt
    CustomizeEditConfirm,
    /// Close the open customize-mode prompt without using it
    CustomizeEditCancel,
    /// Open the search or the filter prompt in customize-mode
    CustomizePrompt(CustomizePrompt),
    /// Repeat the last search in customize-mode
    CustomizeSearchAgain(crate::choose_tree::SearchDir),
    /// Reset selected option to default in customize-mode
    CustomizeResetDefault,
    /// Set filter string in customize-mode
    CustomizeFilter(String),
    /// Run an arbitrary command through the server-side execute_command_string
    /// path (same path as keybindings and command prompt).  Response channel
    /// carries "OK" on success or an error string.
    RunCommand(String, mpsc::Sender<String>),
    /// Ok(true): sent to the session the line names; Ok(false): this
    /// session's; Err: tmux's error for the target (nothing ran).
    ForwardToOtherSession(String, mpsc::Sender<Result<bool, String>>),
    /// The same decision without sending: Ok(None) this session's,
    /// Ok(Some((port, key, line))) another live session's, Err tmux's error.
    DecideOtherSession(String, mpsc::Sender<Result<Option<(u16, String, String)>, String>>),
}

/// Global flag set by PTY reader threads when new output arrives.
/// The server loop checks this to use a shorter recv_timeout, reducing
/// keystroke-to-display latency for nested shells (e.g. WSL inside pwsh).
pub static PTY_DATA_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The `program-status` option, read by every pane's parser thread before each
/// batch so panes created later and warm panes all follow the one switch.
pub static PROGRAM_STATUS_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tests that need `PROGRAM_STATUS_ENABLED` in a given state hold this for
/// their whole run: the switch is process wide, and a parallel test flipping
/// it changes what every live parser thread answers.
#[cfg(test)]
pub(crate) fn program_status_switch_for_test(on: bool) -> ProgramStatusSwitchGuard {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous = PROGRAM_STATUS_ENABLED.swap(on, std::sync::atomic::Ordering::AcqRel);
    ProgramStatusSwitchGuard { _lock: lock, previous }
}

#[cfg(test)]
pub(crate) struct ProgramStatusSwitchGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    previous: bool,
}

#[cfg(test)]
impl Drop for ProgramStatusSwitchGuard {
    fn drop(&mut self) {
        PROGRAM_STATUS_ENABLED.store(self.previous, std::sync::atomic::Ordering::Release);
    }
}

/// Sender for the server loop's control channel, published once at server
/// start so threads that have no `AppState` can wake the loop.
///
/// A `mpsc::Sender` is `Send` but not `Sync`, hence the mutex; it is taken only
/// once per coalesced wake, so the lock is never contended in practice.
static WAKE_TX: std::sync::OnceLock<std::sync::Mutex<mpsc::Sender<CtrlReq>>> =
    std::sync::OnceLock::new();

/// True while a `CtrlReq::PtyWake` is queued and not yet consumed.
static WAKE_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Publish the control sender. Called once, from the server loop's setup.
pub fn set_wake_sender(tx: mpsc::Sender<CtrlReq>) {
    let _ = WAKE_TX.set(std::sync::Mutex::new(tx));
}

/// Wake the server loop because a pane just published new screen state.
///
/// Without this the loop learns about pty output only when its `recv_timeout`
/// expires, so every echoed keystroke waited out the poll interval on its way
/// to the render, for a hop whose real work is tens of microseconds.
///
/// Measured with `pty_trace`, from the parser publishing a batch (`p`) to the
/// loop having the frame built, 40 single keystrokes into a raw echo child:
///
///   before   1.06ms median, and the echo reached the client as a dump-state
///            RESPONSE (47 of 50 frames) rather than as a push
///   after    0.22ms median, and 49 of 50 frames went out as pushes
///
/// At most ONE wake is ever in flight (`WAKE_PENDING`), so a pane flooding the
/// screen cannot flood the control channel: the first batch queues a wake, and
/// every batch until the loop consumes it is free.
pub fn wake_server_loop() {
    // Nobody is watching: the frame this would produce has no destination, and
    // the loop's own 16ms/50ms cadence still picks the data up for alerts and
    // activity. Waking here would only spend CPU on a detached session.
    // A control client watches too: its %output is sent from the loop, which
    // otherwise sat out its 50ms idle wait while a pane flooded (#875).
    if !has_frame_receivers()
        && !crate::control_ring::CONTROL_CLIENTS_PRESENT.load(std::sync::atomic::Ordering::Acquire)
    {
        return;
    }
    if WAKE_PENDING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let sent = WAKE_TX
        .get()
        .and_then(|m| m.lock().ok().map(|tx| tx.send(CtrlReq::PtyWake).is_ok()))
        .unwrap_or(false);
    if !sent {
        // No loop to wake (not the server process, or it is shutting down).
        // Clear the latch so a later wake is not swallowed forever.
        WAKE_PENDING.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Called by the server loop when it takes the wake off the channel, which
/// re-arms `wake_server_loop`.
pub fn clear_wake_pending() {
    WAKE_PENDING.store(false, std::sync::atomic::Ordering::Release);
}

/// Set by the parser thread when any pane's `cpr_pending` flag is raised.
/// Lets the server loop skip the tree walk when no CPR response is needed.
pub static CPR_DATA_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Issue #473: set by the parser thread when any pane's `color_query_pending`
/// bitmask is raised.  Lets the server loop skip the tree walk when no color
/// query response is needed.
pub static COLOR_QUERY_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Issue #597: device-attribute and mode replies (DA1, DA2, DSR 5, DECRQM)
/// that the parser thread has composed and the server loop still has to write
/// into the owning pane's PTY input.
///
/// A global keyed by pane id rather than a field on `Pane`, for the same
/// reason `PIPE_WRITERS` is one: the queue has to be reachable from a pane's
/// parser thread, which holds a pane id and nothing else, and every pane kind
/// (tree pane, warm spare, popup, float) would otherwise need its own copy of
/// the field threaded through its own constructor.
///
/// The replies go out on the PTY writer, not through
/// `mouse_inject::send_vt_response`, because the thing waiting for a DA1 answer
/// at pane startup is the console host itself: OpenConsole opens the stream
/// with `ESC[1t ESC[c` before the child's console connect completes, and it
/// reads the answer off the input pipe.  A console input record would never
/// reach it.  This is also the path the ESC[6n responder already uses, and it
/// is proven under both hosts (see `drain_cpr_pending`).
pub static DEVICE_REPLIES: Mutex<Vec<(usize, std::time::Instant, Vec<u8>)>> =
    Mutex::new(Vec::new());

/// How long a queued reply waits for its pane to become reachable before it is
/// dropped.
///
/// A warm spare is built on a worker thread and only reaches `app.warm_pane`
/// when the server loop takes it off the refill channel, so its console host's
/// `ESC[c` can easily arrive while the pane is in neither the window tree nor
/// the pool.  Draining on the raised gate alone would then find no owner, and
/// with the gate already cleared the reply would sit in the queue forever while
/// the spare waited out the host's full three second timeout: measured as a
/// cold first session at 4507 ms against 1392 ms on the inbox host.  So the
/// drain re-arms the gate while anything is still queued, and this bound is
/// what stops a reply for a pane that will never be reachable (a proxy pane,
/// or one killed in the gap) from re-arming it forever.
const DEVICE_REPLY_TTL: std::time::Duration = std::time::Duration::from_secs(10);

/// Cheap gate for `DEVICE_REPLIES`, the same shape as `CPR_DATA_PENDING`: the
/// server loop pays one atomic per pass while no pane has asked anything.
pub static DEVICE_REPLY_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Queue a device reply for `pane_id` and raise the gate.  Called from a
/// pane's parser thread (issue #597).
pub fn push_device_reply(pane_id: usize, bytes: Vec<u8>) {
    if bytes.is_empty() { return; }
    if let Ok(mut q) = DEVICE_REPLIES.lock() {
        // A pane whose child asks and never reads (or a pane whose server loop
        // has already gone) must not grow this without bound.
        const MAX_QUEUED: usize = 64;
        if q.len() >= MAX_QUEUED { q.remove(0); }
        q.push((pane_id, std::time::Instant::now(), bytes));
    }
    DEVICE_REPLY_PENDING.store(true, std::sync::atomic::Ordering::Release);
}

/// Take every queued reply for `pane_id`, concatenated in arrival order.
/// Returns `None` when this pane has nothing waiting (issue #597).
pub fn take_device_replies(pane_id: usize) -> Option<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    if let Ok(mut q) = DEVICE_REPLIES.lock() {
        if q.is_empty() { return None; }
        q.retain(|(id, _, bytes)| {
            if *id == pane_id { out.extend_from_slice(bytes); false } else { true }
        });
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Called at the end of a drain pass: expire anything that has waited past
/// `DEVICE_REPLY_TTL` and leave the gate raised if a reply is still waiting for
/// a pane that was not reachable this pass (issue #597).
pub fn rearm_device_replies() {
    let still_waiting = match DEVICE_REPLIES.lock() {
        Ok(mut q) => {
            if !q.is_empty() {
                let now = std::time::Instant::now();
                q.retain(|(_, queued, _)| now.duration_since(*queued) < DEVICE_REPLY_TTL);
            }
            !q.is_empty()
        }
        Err(_) => false,
    };
    if still_waiting {
        DEVICE_REPLY_PENDING.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// Issue #473: the host terminal color spec captured by the client at startup
/// (before the input pump starts), consumed by `establish_connection` which
/// reports it to the server on every (re)connect.  `None` inside means the
/// query ran but the host reported nothing usable.
pub static HOST_COLORS_SPEC: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// Bit assignments for `Pane::color_query_pending` (issue #473).
/// Bits 0-15 are the OSC 4 palette indexes.
pub const COLOR_QUERY_FG: u32 = 1 << 16;   // OSC 10;?
pub const COLOR_QUERY_BG: u32 = 1 << 17;   // OSC 11;?
pub const COLOR_QUERY_SCHEME: u32 = 1 << 18; // CSI ?996n

/// Issue #556: process-wide snapshot of `AppState::host_colors`, readable from
/// pane reader threads so color queries can be answered synchronously at
/// detection instead of waiting for a server-loop tick.  `None` means no
/// client has reported host colors yet — `shared_host_colors()` then falls
/// back to the `PSMUX_HOST_COLORS` override / Campbell defaults, the same
/// resolution the server loop applies to `app.host_colors`.
pub static HOST_COLORS_SHARED: std::sync::Mutex<Option<HostColors>> = std::sync::Mutex::new(None);

/// Resolve the colors to answer pane color queries with, from any thread.
pub fn shared_host_colors() -> HostColors {
    if let Ok(g) = HOST_COLORS_SHARED.lock() {
        if let Some(hc) = g.as_ref() { return hc.clone(); }
    }
    std::env::var("PSMUX_HOST_COLORS").ok()
        .map(|s| HostColors::from_spec(&s))
        .filter(|hc| hc.has_any() || hc.dark.is_some())
        .unwrap_or_else(HostColors::campbell)
}

/// Publish the latest client-reported host colors for reader threads.
pub fn set_shared_host_colors(hc: Option<HostColors>) {
    point_shared_host_colors(hc);
    // A pane with no background of its own takes its light or dark from
    // these, so a program that asked for reports may be due one.
    crate::pane_theme::request_check();
}

/// Point the reader threads at these host colors without asking the loop to
/// look at the panes: the shared server (#798) re-points them at the session
/// it enters before every request and upkeep pass, which reports nothing new.
/// Through `set_shared_host_colors` that wake started the next pass at once,
/// so the shared loop never slept while a frame receiver (any persistent
/// connection) was open: one core spun for as long as it stayed open.
pub fn point_shared_host_colors(hc: Option<HostColors>) {
    if let Ok(mut g) = HOST_COLORS_SHARED.lock() { *g = hc; }
}

/// Issue #473: the host terminal's colors, as reported by an attached client
/// (which queries its host terminal with OSC 10/11/4 at attach time), or the
/// `PSMUX_HOST_COLORS` environment override.  Used to answer terminal color
/// queries issued by pane applications.  All values are RGB triples.
#[derive(Clone, Debug, PartialEq)]
pub struct HostColors {
    pub fg: Option<(u8, u8, u8)>,
    pub bg: Option<(u8, u8, u8)>,
    pub palette: [Option<(u8, u8, u8)>; 16],
    /// Some(true) = dark scheme, Some(false) = light. None = derive from bg.
    pub dark: Option<bool>,
}

impl HostColors {
    pub fn empty() -> Self {
        Self { fg: None, bg: None, palette: [None; 16], dark: None }
    }

    /// True when enough colors are known to be worth reporting.
    pub fn has_any(&self) -> bool {
        self.fg.is_some() || self.bg.is_some() || self.palette.iter().any(|p| p.is_some())
    }

    /// Windows Terminal "Campbell" defaults, used when no host colors are known.
    /// A valid (if generic) palette beats no reply: applications at least get a
    /// well-formed response instead of timing out.
    ///
    /// It holds no reported light or dark: that is what the outer terminal
    /// says of itself, and it would win over a pane's own background
    /// (crate::pane_theme::is_dark). The dark background says dark anyway.
    pub fn campbell() -> Self {
        Self {
            fg: Some((0xCC, 0xCC, 0xCC)),
            bg: Some((0x0C, 0x0C, 0x0C)),
            palette: [
                Some((0x0C, 0x0C, 0x0C)), Some((0xC5, 0x0F, 0x1F)),
                Some((0x13, 0xA1, 0x0E)), Some((0xC1, 0x9C, 0x00)),
                Some((0x00, 0x37, 0xDA)), Some((0x88, 0x17, 0x98)),
                Some((0x3A, 0x96, 0xDD)), Some((0xCC, 0xCC, 0xCC)),
                Some((0x76, 0x76, 0x76)), Some((0xE7, 0x48, 0x56)),
                Some((0x16, 0xC6, 0x0C)), Some((0xF9, 0xF1, 0xA5)),
                Some((0x3B, 0x78, 0xFF)), Some((0xB4, 0x00, 0x9E)),
                Some((0x61, 0xD6, 0xD6)), Some((0xF2, 0xF2, 0xF2)),
            ],
            dark: None,
        }
    }

    /// True when the scheme is dark.  Uses the explicit `dark` flag when the
    /// host reported one (CSI ?997 response), else the background as tmux's
    /// `colour_totheme` reads it (crate::pane_theme::rgb_is_dark).
    pub fn is_dark(&self) -> bool {
        crate::pane_theme::is_dark(self, None)
    }

    /// Serialize to the compact single-token wire form used by the client's
    /// `host-colors` control line: `fg=RRGGBB,bg=RRGGBB,0=RRGGBB,...,dark=1`.
    pub fn to_spec(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some((r, g, b)) = self.fg { parts.push(format!("fg={:02x}{:02x}{:02x}", r, g, b)); }
        if let Some((r, g, b)) = self.bg { parts.push(format!("bg={:02x}{:02x}{:02x}", r, g, b)); }
        for (i, p) in self.palette.iter().enumerate() {
            if let Some((r, g, b)) = p { parts.push(format!("{}={:02x}{:02x}{:02x}", i, r, g, b)); }
        }
        if let Some(d) = self.dark { parts.push(format!("dark={}", if d { 1 } else { 0 })); }
        parts.join(",")
    }

    /// Parse the wire form produced by `to_spec`.  Unknown keys are ignored.
    pub fn from_spec(spec: &str) -> Self {
        let mut hc = Self::empty();
        for part in spec.split(',') {
            let Some((key, val)) = part.split_once('=') else { continue };
            if key == "dark" {
                hc.dark = match val { "1" => Some(true), "0" => Some(false), _ => None };
                continue;
            }
            let Some(rgb) = parse_hex_rgb(val) else { continue };
            match key {
                "fg" => hc.fg = Some(rgb),
                "bg" => hc.bg = Some(rgb),
                _ => {
                    if let Ok(i) = key.parse::<usize>() {
                        if i < 16 { hc.palette[i] = Some(rgb); }
                    }
                }
            }
        }
        hc
    }
}

/// Parse `RRGGBB` (6 hex digits, no `#`).
pub fn parse_hex_rgb(s: &str) -> Option<(u8, u8, u8)> {
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((r, g, b))
}

/// Parse an X11-style color reply payload: `rgb:RR/GG/BB`, `rgb:RRRR/GGGG/BBBB`
/// (1-4 hex digits per channel, scaled to 8-bit), or `#RRGGBB`.
pub fn parse_x11_color(s: &str) -> Option<(u8, u8, u8)> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex_rgb(hex);
    }
    let body = s.strip_prefix("rgb:")?;
    let mut chans = body.split('/');
    let mut out = [0u8; 3];
    for slot in out.iter_mut() {
        let c = chans.next()?;
        if c.is_empty() || c.len() > 4 || !c.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
        let v = u16::from_str_radix(c, 16).ok()?;
        // Scale to 8-bit based on the number of digits given.
        let max = (16u32.pow(c.len() as u32) - 1) as u32;
        *slot = ((v as u32 * 255 + max / 2) / max) as u8;
    }
    if chans.next().is_some() { return None; }
    Some((out[0], out[1], out[2]))
}

/// Issue #440: `pipe-pane` output routing.
///
/// A pane's PTY reader thread tees every raw output chunk to any pipe writer
/// registered under its `pane_id`, so `pipe-pane -o '<cmd>'` actually receives
/// the pane transcript on the child's stdin (previously the child was spawned
/// with a piped stdin that nothing ever wrote to, so it blocked on an empty
/// pipe forever and the sink stayed 0 bytes).
///
/// `PIPE_PANE_COUNT` is a cheap gate: it lets every reader thread skip the mutex
/// entirely in the overwhelmingly common case where no pipe is active, so panes
/// that are not being piped pay nothing. The server handler (`CtrlReq::PipePane`)
/// pushes/removes owned sink entries and keeps the count in sync.
pub static PIPE_PANE_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Writers are boxed so the same tee path serves both pipe-pane child stdins
/// and cross-session forward tunnels (TcpStream) without a second reader
/// competing for the ConPTY output pipe.
pub static PIPE_WRITERS: Mutex<Vec<(usize, crate::pipe_pane::PipeWriter)>> = Mutex::new(Vec::new());

/// Issue #685: the low sixteen OSC 4 palette entries of every pane that has
/// set any, mirrored out of the pane's `vt100::Screen` so the server loop's
/// colour path can read them without taking the parser lock.
///
/// tmux answers an `OSC 4;<i>;?` query from the pane's own palette first
/// (`input.c:2947` `colour_palette_get`) and only asks the real terminal when
/// the pane has no entry of its own (`input_add_request`,
/// `INPUT_REQUEST_PALETTE`).  The pane's parser thread answers from the
/// palette it has in hand (`pane::pane_replies`); this mirror is for the
/// server loop, which answers instead when that injection fails (issue #473),
/// so the parser thread publishes here after each batch that changed the
/// palette.
///
/// `PANE_PALETTE_ANY` is the same cheap gate `PIPE_PANE_COUNT` is: while no
/// pane in this server has ever set a palette entry, the responder never takes
/// the mutex, so nothing about the existing path changes.  Only indexes 0..=15
/// are mirrored because that is the whole range the query scanner recognises.
pub static PANE_PALETTE_ANY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub static PANE_PALETTES: Mutex<Vec<(usize, [Option<(u8, u8, u8)>; 16])>> =
    Mutex::new(Vec::new());

/// Publish (or, with an all-`None` table, withdraw) one pane's mirrored
/// palette.  Called from the pane parser thread only when the palette
/// generation moved.
pub fn publish_pane_palette(pane_id: usize, entries: [Option<(u8, u8, u8)>; 16]) {
    let any = entries.iter().any(Option::is_some);
    let Ok(mut table) = PANE_PALETTES.lock() else { return };
    match table.iter_mut().find(|(id, _)| *id == pane_id) {
        Some(slot) if any => slot.1 = entries,
        Some(_) => {
            table.retain(|(id, _)| *id != pane_id);
        }
        None if any => table.push((pane_id, entries)),
        None => {}
    }
    PANE_PALETTE_ANY.store(!table.is_empty(), std::sync::atomic::Ordering::Release);
}

/// This pane's mirrored palette, if it has one.
#[must_use]
pub fn pane_palette(pane_id: usize) -> Option<[Option<(u8, u8, u8)>; 16]> {
    if !PANE_PALETTE_ANY.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    let table = PANE_PALETTES.lock().ok()?;
    table.iter().find(|(id, _)| *id == pane_id).map(|(_, e)| *e)
}

/// Tracked persistent client TCP streams.
/// Connection handlers register clones here so the server can explicitly
/// `shutdown()` them before `process::exit(0)`.  Without this, Windows
/// does not reliably deliver TCP RST on loopback sockets when a process
/// exits, leaving the client's blocking `read_line()` stuck forever.
static PERSISTENT_STREAMS: std::sync::Mutex<Vec<(u64, std::net::TcpStream)>> = std::sync::Mutex::new(Vec::new());

/// Register a persistent client stream tagged with client_id (call from connection handler).
pub fn register_persistent_stream(client_id: u64, stream: &std::net::TcpStream) {
    if let Ok(cloned) = stream.try_clone() {
        if let Ok(mut v) = PERSISTENT_STREAMS.lock() {
            v.push((client_id, cloned));
        }
    }
}

/// Remove a specific client's entry from PERSISTENT_STREAMS without shutting
/// it down. Called by the writer-thread Guard on normal disconnect — the socket
/// is already shut down via ws_shutdown at that point, so we only need to drop
/// the dead clone from the Vec to prevent unbounded accumulation.
pub fn deregister_persistent_stream(client_id: u64) {
    if let Ok(mut v) = PERSISTENT_STREAMS.lock() {
        v.retain(|(cid, _)| *cid != client_id);
    }
}

/// True when a persistent stream is still tracked for this client id.
///
/// The reaper logs it so a registry entry removed while the connection is
/// still open can be told apart in the debug log.
pub fn has_persistent_stream(client_id: u64) -> bool {
    PERSISTENT_STREAMS
        .lock()
        .map(|v| v.iter().any(|(cid, _)| *cid == client_id))
        .unwrap_or(false)
}

/// Close everything a client's connection owns: the tracked TCP stream, its
/// frame-push slot, its directive channel and its frame channel.
///
/// The client registry and the connection are two different things, and
/// dropping one without the other leaves a client that keeps *receiving*
/// frames (its writer thread and persistent stream are untouched) while
/// nothing ever reads its input again (the reader that just ended was the only
/// reader there is). That client is invisible in `list-clients` and completely
/// dead to the user: clicks, wheel and keystrokes do nothing while the screen
/// keeps updating, and the only way out is to restart the client by hand.
///
/// Closing the connection instead makes the client see EOF, so it reconnects
/// under a fresh client id and its input works again.
pub fn teardown_client_connection(client_id: u64) {
    shutdown_client_stream(client_id);
    deregister_persistent_stream(client_id);
    deregister_frame_channel(client_id);
}

/// Shut down all tracked persistent client streams so their readers get EOF.
pub fn shutdown_persistent_streams() {
    if let Ok(mut v) = PERSISTENT_STREAMS.lock() {
        for (_, s) in v.drain(..) {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// Shut down a specific client's persistent stream and remove its frame sender.
/// Used by force-detach to disconnect a targeted client.
pub fn shutdown_client_stream(client_id: u64) {
    if let Ok(mut v) = PERSISTENT_STREAMS.lock() {
        v.retain(|(cid, s)| {
            if *cid == client_id {
                let _ = s.shutdown(std::net::Shutdown::Both);
                false
            } else {
                true
            }
        });
    }
    if let Ok(mut v) = FRAME_PUSH_SLOTS.lock() {
        v.retain(|r| r.client_id != client_id);
    }
    remove_directive_channel(client_id);
}

/// Server-push frame slot for persistent (attached) clients.
///
/// Each slot holds at most one pending frame. `push_frame()` overwrites any
/// unconsumed frame; frames are full snapshots, so a stale ready frame has
/// no value once a newer one exists. Memory is bounded to O(clients), not
/// O(frames).
///
/// The slot uses `Mutex<Option<String>>`. The producer (main loop's
/// `push_frame`) locks, replaces, unlocks. The consumer (writer thread)
/// locks, takes, unlocks, then writes to TCP *outside* the lock. Neither
/// side ever holds the lock across blocking I/O, so a slow client cannot
/// stall the main event loop.
///
/// Design constraints:
///   - The lock must not be held across blocking I/O. The writer thread
///     does TCP writes that can block (slow client, full kernel buffer).
///     A design where the writer holds a lock during the write -- and the
///     producer also takes that lock to enqueue -- lets a slow client
///     stall the server main loop.
///   - Per-client storage must be bounded. An unbounded queue (e.g. plain
///     `mpsc::channel`) leaks memory under sustained producer-faster-than-
///     consumer load (rapid copy-mode scroll).
///   - `std::sync::atomic` has no atomic-swap for owned heap values;
///     `AtomicPtr<String>` would require `unsafe` ownership management.
///     `arc-swap` would be lock-free but adds a third-party dependency
///     for a path that is not measured-hot.
pub type FrameSlot = std::sync::Arc<std::sync::Mutex<Option<String>>>;

/// What can wake a persistent connection's writer thread.
///
/// The writer has two producers, command responses and pushed frames, and an
/// `mpsc::Receiver` can only block on one channel. Before this enum the frame
/// slot was the producer it could NOT block on, so every pushed frame waited
/// out the response channel's 5ms `recv_timeout`, for a hop whose work is one
/// `write!`. Carrying both on one channel makes the writer wake on whichever
/// arrives first.
///
/// Measured with `pty_trace`, from the push filling the slot (`f`) to the
/// writer putting the frame on the socket (`t`): 3.20ms median before (n=3,
/// because before this change almost nothing took the push path at all),
/// 0.068ms median after (n=49).
pub enum WriterWake {
    /// A command response is coming; the receiver carries its text.
    Resp(mpsc::Receiver<String>),
    /// A frame was pushed into this client's slot. Carries nothing, because
    /// the slot always holds the newest snapshot and the writer reads it.
    Frame,
}

/// One persistent client's push slot.
struct FrameReceiver {
    client_id: u64,
    slot: FrameSlot,
    poke: mpsc::Sender<WriterWake>,
    /// [`frame_key`] of the last frame this client was given (pushed, or
    /// answered to its own dump-state), `None` before the first one.
    last_key: Option<u64>,
}

static FRAME_PUSH_SLOTS: std::sync::Mutex<Vec<FrameReceiver>> =
    std::sync::Mutex::new(Vec::new());

/// Register a frame slot for a persistent connection's writer thread.
///
/// `poke` is the writer's own wake channel, used to tell it a frame landed.
/// Returns the slot Arc for the writer thread to consume from.
pub fn register_frame_channel(client_id: u64, poke: mpsc::Sender<WriterWake>) -> FrameSlot {
    let slot: FrameSlot = std::sync::Arc::new(std::sync::Mutex::new(None));
    if let Ok(mut v) = FRAME_PUSH_SLOTS.lock() {
        v.push(FrameReceiver { client_id, slot: slot.clone(), poke, last_key: None });
    }
    slot
}

/// What identifies a frame's content for [`frame_owed`]: a hash of the
/// whole line, or `None` when it carries a one shot (bell, clipboard write,
/// image bytes). Those are events, not screen state, so such a frame is
/// always delivered even when an earlier frame looked the same.
pub(crate) fn frame_key(frame: &str) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let mut probe = frame.to_string();
    if !crate::frame_oneshot::take(&mut probe).is_empty() {
        return None;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    frame.hash(&mut h);
    Some(h.finish())
}

/// Whether a client must be sent a frame whose key is `key`.
///
/// tmux redraws a client only when something it shows changed: a command
/// that changes nothing (a `list-sessions`, a `show-options`, a
/// `display-message -p` from a script polling the session) puts nothing on
/// the client's tty. Here every request used to end in a pushed frame, so
/// anything querying a session once a second sent its attached clients a
/// byte for byte copy of the screen they already had, and the client parsed
/// and repainted all of it (the #232 status-interval suite saw a second frame
/// tens of milliseconds after each real one).
///
/// The same content is skipped only when the client already has it and
/// nothing older is still waiting in its slot: an unread older frame must be
/// replaced, or the writer would put the stale screen on the wire last.
pub(crate) fn frame_owed(last_key: Option<u64>, key: Option<u64>, slot_pending: bool) -> bool {
    match key {
        None => true,
        Some(k) => slot_pending || last_key != Some(k),
    }
}

impl CtrlReq {
    /// A request that only reads state and answers on its channel: it
    /// changes nothing an attached client draws, so it owes no frame (tmux
    /// redraws nothing for a `list-sessions`, a `show-options` or a
    /// `display-message -p`). list-windows, list-panes and display-message
    /// copy the panes' OSC titles over before they read; their arms mark the
    /// frame dirty themselves when that changed a title. A display-message
    /// that shows its text on the status line is not a query.
    pub(crate) fn is_read_only_query(&self) -> bool {
        matches!(self,
            CtrlReq::DisplayMessage(_, _, _, false, ..)
            | CtrlReq::DisplayMessageById(_, _, _, false, ..)
            | CtrlReq::ListWindows(_)
            | CtrlReq::ListWindowsTmux(_)
            | CtrlReq::ListWindowsFormat(..)
            | CtrlReq::ListPanes(_)
            | CtrlReq::ListPanesFormat(..)
            | CtrlReq::ListAllPanes(_)
            | CtrlReq::ListAllPanesFormat(..)
            | CtrlReq::CapturePane(..)
            | CtrlReq::CapturePaneStyled(..)
            | CtrlReq::CapturePaneRange(..)
            // A -t lookup; a failed one marks the frame dirty itself for
            // the status line error.
            | CtrlReq::ValidateTarget { .. }
            | CtrlReq::ResolveTarget { .. }
            | CtrlReq::SessionInfo(_)
            | CtrlReq::SessionInfoFormat(..)
            | CtrlReq::HasSession(_)
            | CtrlReq::ListTree(..)
            | CtrlReq::DumpLayout(_)
            | CtrlReq::ExpandFormat(..)
            | CtrlReq::SessionOptionQuery(..)
            | CtrlReq::ScopeSessionListing(..)
            | CtrlReq::ShowOptions(_)
            | CtrlReq::UserOptionListing(..)
            | CtrlReq::ShowOptionsFormat(..)
            | CtrlReq::ShowWindowOptions(_)
            | CtrlReq::ListKeys(_)
            | CtrlReq::ListKeyNotes(..)
            | CtrlReq::ListBuffers(_)
            | CtrlReq::ListBuffersFormat(..)
            | CtrlReq::ShowBuffer(_)
            | CtrlReq::ShowNamedBuffer(..)
        )
    }
}

/// Push a serialized frame to all persistent clients.
/// Overwrites any unconsumed frame; frames are full snapshots, so only
/// the latest matters. The lock is held only for the duration of an
/// Option::replace, never across I/O.
/// Dead slots (poisoned mutex) are pruned automatically.
/// A client that already has this exact frame is not sent it again
/// ([`frame_owed`]).
pub fn push_frame(frame: &str) {
    push_frame_inner(frame, None, None);
}

/// Put `frame` in the slots of the clients `to` and no others: a frame of the
/// shared server is one session's screen (server/shared/frame.rs), which also
/// decides who is owed it. `answered` is the client whose dump-state reply
/// `frame` is, as for [`push_frame_answered`].
pub fn push_frame_to(frame: &mut String, to: &[u64], answered: Option<u64>) {
    let carried = push_frame_inner(frame, answered, Some(to));
    merge_carried(frame, carried);
}

/// Forget what every client was last given, so the next frame reaches all
/// of them even if nothing in it changed: `refresh-client` asks for exactly
/// that redraw, and an attach or a client resize repaints from scratch.
pub fn invalidate_delivered_frames() {
    if let Ok(mut slots) = FRAME_PUSH_SLOTS.lock() {
        for r in slots.iter_mut() {
            r.last_key = None;
        }
    }
}

/// Fan out a dump-state reply. The requester keeps its confirming screen
/// push, but its one-shots travel only in the reply. Any older unread events
/// move out of its slot into that reply, before the newer reply's events.
pub fn push_frame_answered(frame: &mut String, answered: Option<u64>) {
    let carried = push_frame_inner(frame, answered, None);
    merge_carried(frame, carried);
}

fn merge_carried(frame: &mut String, mut carried: crate::frame_oneshot::OneShots) {
    if !carried.is_empty() {
        carried.merge_newer(crate::frame_oneshot::take(frame));
        crate::frame_oneshot::append(frame, &carried);
    }
}

/// Keep the new frame immutable throughout fanout: events carried from the
/// requester's slot belong to its reply, never to another client's frame.
/// With `to`, only those clients get the frame, and each of them does.
fn push_frame_inner(frame: &str, answered: Option<u64>, to: Option<&[u64]>) -> crate::frame_oneshot::OneShots {
    let key = frame_key(frame);
    let mut carried = crate::frame_oneshot::OneShots::default();
    if let Ok(mut slots) = FRAME_PUSH_SLOTS.lock() {
        slots.retain_mut(|r| {
            let FrameReceiver { client_id, slot, poke, last_key } = r;
            if to.is_some_and(|to| !to.contains(client_id)) {
                return true;
            }
            match slot.lock() {
                Ok(mut s) => {
                    // The client whose dump-state this answers is pushed the
                    // frame as well, always: readers confirm a state by the
                    // pushed copy that follows the reply (the creation timers
                    // in test_perf_vs_terminals wait for two matching frames
                    // and nudge with dump-state in between), as they always
                    // got it. A full reply is built only when something
                    // changed or the client has never had one, so this is one
                    // copy per real change, not one per poll.
                    let requester = Some(*client_id) == answered;
                    if !requester && to.is_none() && !frame_owed(*last_key, key, s.is_some()) {
                        return true;
                    }
                    *last_key = key;
                    // Only an empty->full transition needs a poke. If a frame
                    // is already waiting the writer has not drained it yet, so
                    // it is either running or already has a wake queued: this
                    // is what keeps a flooding pane from queueing one message
                    // per batch.
                    let was_empty = s.is_none();
                    let mut frame = frame.to_string();
                    // An unread frame being replaced keeps its clipboard
                    // write and bell (frame_oneshot): they are events, not
                    // screen state, and the newer snapshot does not have them.
                    if requester {
                        // The connection writer sends replies before its slot.
                        // Move older events to that ordered carrier, and omit
                        // the new reply's events from the confirming push.
                        crate::frame_oneshot::take(&mut frame);
                        if let Some(mut older) = s.take() {
                            carried.merge_newer(crate::frame_oneshot::take(&mut older));
                        }
                    } else if let Some(mut older) = s.take() {
                        crate::frame_oneshot::supersede(&mut older, &mut frame);
                    }
                    *s = Some(frame);
                    drop(s);
                    if was_empty {
                        let _ = poke.send(WriterWake::Frame);
                    }
                    true
                }
                Err(_) => false, // writer thread panicked; prune
            }
        });
    }
    carried
}

/// Check if any persistent clients are registered for push.
pub fn has_frame_receivers() -> bool {
    FRAME_PUSH_SLOTS.lock().map_or(false, |v| !v.is_empty())
}

/// Remove the frame slot for a specific client. Called by the writer thread
/// on exit so the server stops pushing to dead slots and has_frame_receivers()
/// returns false when no live clients remain.
pub fn deregister_frame_channel(client_id: u64) {
    if let Ok(mut v) = FRAME_PUSH_SLOTS.lock() {
        v.retain(|r| r.client_id != client_id);
    }
}

/// Per-client directive channels (queued, not overwritten like frame slots).
/// Used for sending commands/directives (e.g. SWITCH) to specific persistent clients
/// without risk of being overwritten by frame pushes.
static DIRECTIVE_CHANNELS: std::sync::Mutex<Vec<(u64, std::sync::mpsc::Sender<String>)>> =
    std::sync::Mutex::new(Vec::new());

/// Register a directive channel for a persistent client. Returns the receiver
/// for the writer thread to poll.
pub fn register_directive_channel(client_id: u64) -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    if let Ok(mut v) = DIRECTIVE_CHANNELS.lock() {
        v.push((client_id, tx));
    }
    rx
}

/// Send a directive to a specific persistent client. Returns true if sent.
pub fn send_directive_to_client(client_id: u64, directive: &str) -> bool {
    let sent = if let Ok(channels) = DIRECTIVE_CHANNELS.lock() {
        channels
            .iter()
            .find(|(cid, _)| *cid == client_id)
            .map_or(false, |(_, tx)| tx.send(directive.to_string()).is_ok())
    } else {
        false
    };
    if sent {
        poke_writer(client_id);
    }
    sent
}

/// Wake a client's writer thread now, so a directive just queued is written
/// at once rather than on the writer's next 5 ms response poll. A spurious
/// `Frame` wake only makes the writer look at an empty slot.
fn poke_writer(client_id: u64) {
    if let Ok(slots) = FRAME_PUSH_SLOTS.lock() {
        for r in slots.iter().filter(|r| r.client_id == client_id) {
            let _ = r.poke.send(WriterWake::Frame);
        }
    }
}

/// A directive that ends the client: it exits as soon as it reads one, so the
/// writer thread closes the connection right after flushing it.
pub fn is_final_directive(directive: &str) -> bool {
    matches!(directive, "DETACH" | "DETACH-KILL-PARENT")
}

/// How long a detached client's writer gets to flush its DETACH before the
/// stream is shut down regardless (a writer stuck on a slow client).
pub const DETACH_FLUSH_BUDGET: std::time::Duration = std::time::Duration::from_millis(50);

/// Shut a detached client's stream once its writer had the chance to flush
/// the DETACH queued just before, WITHOUT holding up the caller.
///
/// The detach arms of the server loop used to sleep 50 ms on the loop itself
/// between queueing DETACH and shutting the stream, so a `detach-client`
/// froze every pane and every other client for that long and took ~80 ms
/// where any other one shot command takes ~28 (measured in a 4 vCPU guest).
/// The writer now closes the stream itself right after the DETACH is out
/// (see `is_final_directive`), and this backstop, on a thread of its own,
/// covers a writer that cannot.
pub fn shutdown_client_stream_after_flush(client_id: u64) {
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + DETACH_FLUSH_BUDGET;
        while std::time::Instant::now() < deadline && directive_channel_open(client_id) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        shutdown_client_stream(client_id);
    });
}

/// Whether a client's writer is still running (its directive channel is
/// removed by the writer's exit guard and by `shutdown_client_stream`).
fn directive_channel_open(client_id: u64) -> bool {
    DIRECTIVE_CHANNELS.lock().map_or(false, |v| v.iter().any(|(cid, _)| *cid == client_id))
}

/// Before the process exits: wait, at most `budget`, for every client writer
/// to have flushed its DETACH and gone. Returns as soon as none is left, so a
/// teardown with clients attached no longer pays a fixed 50 ms.
pub fn wait_client_writers_gone(budget: std::time::Duration) {
    let deadline = std::time::Instant::now() + budget;
    while std::time::Instant::now() < deadline {
        let any = DIRECTIVE_CHANNELS.lock().map_or(false, |v| !v.is_empty());
        if !any {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Unit tests that capture what a command sends a client, keyed by the test
/// thread that registered each channel. Tests run in parallel threads of one
/// process, and a command run with no client of its own broadcasts (a
/// chooser with no `latest_client_id`, for one), which landed in whichever
/// capture another test had open and failed it with a directive it never
/// asked for. A broadcast reaches a capture only from its own thread.
#[cfg(test)]
static THREAD_SCOPED_CHANNELS: std::sync::Mutex<Vec<(u64, std::thread::ThreadId)>> =
    std::sync::Mutex::new(Vec::new());

/// [`register_directive_channel`] for a unit test capture: only this thread's
/// broadcasts reach it. Removed with [`remove_directive_channel`].
#[cfg(test)]
pub fn register_directive_capture(client_id: u64) -> std::sync::mpsc::Receiver<String> {
    if let Ok(mut v) = THREAD_SCOPED_CHANNELS.lock() {
        v.push((client_id, std::thread::current().id()));
    }
    register_directive_channel(client_id)
}

/// A capture another test thread registered, which this thread's broadcast
/// must not reach.
#[cfg(test)]
fn other_threads_capture(client_id: u64) -> bool {
    let me = std::thread::current().id();
    THREAD_SCOPED_CHANNELS
        .lock()
        .map_or(false, |v| v.iter().any(|(cid, owner)| *cid == client_id && *owner != me))
}

/// Send a directive to ALL persistent clients.
/// Returns how many clients the directive was queued for, so a teardown can
/// skip waiting for writers to flush it when nobody is attached.
pub fn send_directive_to_all_clients(directive: &str) -> usize {
    let mut told: Vec<u64> = Vec::new();
    if let Ok(channels) = DIRECTIVE_CHANNELS.lock() {
        for (cid, tx) in channels.iter() {
            #[cfg(test)]
            if other_threads_capture(*cid) {
                continue;
            }
            let _ = tx.send(directive.to_string());
            told.push(*cid);
        }
    }
    for cid in &told {
        poke_writer(*cid);
    }
    told.len()
}

/// Remove a client's directive channel (called on disconnect).
pub fn remove_directive_channel(client_id: u64) {
    if let Ok(mut v) = DIRECTIVE_CHANNELS.lock() {
        v.retain(|(cid, _)| *cid != client_id);
    }
    #[cfg(test)]
    if let Ok(mut v) = THREAD_SCOPED_CHANNELS.lock() {
        v.retain(|(cid, _)| *cid != client_id);
    }
}

/// Global counter shared by interactive and control-mode clients.
static NEXT_CLIENT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Allocate a process-wide unique client ID.
pub fn next_client_id() -> u64 {
    NEXT_CLIENT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Wait-for operation types
#[derive(Clone, Copy)]
pub enum WaitForOp {
    Wait,
    Lock,
    Signal,
    Unlock,
}

/// Parsed target specification from -t argument.
#[derive(Debug, Clone, Default)]
pub struct ParsedTarget {
    pub session: Option<String>,
    pub window: Option<usize>,
    pub window_name: Option<String>,
    pub pane: Option<usize>,
    pub pane_is_id: bool,
    pub window_is_id: bool,
}

#[cfg(test)]
#[path = "../tests-rs/test_pr267_backpressure_proof.rs"]
mod tests_pr267_backpressure;

#[cfg(test)]
#[path = "../tests-rs/test_issue232_unchanged_frame.rs"]
mod tests_issue232_unchanged_frame;

#[cfg(test)]
#[path = "../tests-rs/test_client_connection_teardown.rs"]
mod tests_client_connection_teardown;

#[cfg(test)]
#[path = "../tests-rs/test_detach_flush_off_loop.rs"]
mod tests_detach_flush_off_loop;

#[cfg(test)]
#[path = "../tests-rs/test_issue434_reap_client.rs"]
mod tests_issue434_reap_client;

#[cfg(test)]
#[path = "../tests-rs/test_kill_descendants_option.rs"]
mod tests_kill_descendants_option;

#[cfg(test)]
#[path = "../tests-rs/test_issue450_heal_option.rs"]
mod tests_issue450_heal_option;

#[cfg(test)]
#[path = "../tests-rs/test_base_index_rebase.rs"]
mod tests_base_index_rebase;

#[cfg(test)]
#[path = "../tests-rs/test_issue601_602_move_swap_window.rs"]
mod tests_issue601_602_move_swap_window;

#[cfg(test)]
#[path = "../tests-rs/test_new_window_index_target.rs"]
mod tests_new_window_index_target;

#[cfg(test)]
#[path = "../tests-rs/test_preview_window_state.rs"]
mod tests_preview_window_state;
