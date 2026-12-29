//! The shared server process (#798 step 2): one per namespace, holding every
//! session of the namespace, each an `AppState` of its own.
//!
//! Shape, and why it is not run_server on a thread per session: run_server is
//! written for a process that IS one session (it exits the process on
//! kill-session, pushes frames to every client of the process, sets the
//! process environment and directory for its session, owns the process's one
//! wake channel). Making it reentrant would change the default path, which
//! the owner ruling forbids. So the shared server has its own loop, here, and
//! calls the per session building blocks unchanged:
//!
//! * every session gets its own loopback listener and its own registry files,
//!   exactly as a per session server writes them (see `registry`), and each
//!   accepted connection goes to the per session protocol handler,
//!   `connection::handle_connection`, unchanged, with that session's channel;
//! * one forwarding thread per session tags its requests with the session
//!   and hands them to the one loop thread, which runs them one at a time;
//! * before a request runs, the loop "enters" the session: it lends the
//!   server wide id counters to the session (`ids`), and points the process
//!   wide things a pane child inherits (PSMUX_TARGET_SESSION, the job
//!   environment's $TMUX, the working directory) at that session, so a pane
//!   spawned for session B never gets session A's values;
//! * each request runs inside `catch_unwind`: a panic ends that one session
//!   (its panes, files and clients) and the others keep running.
//!
//! The server exits when its last session ends (tmux with exit-empty), or on
//! kill-server. It never uses the per session `__warm__` standby and keeps no
//! spare panes in step 2.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::super::*;
use super::buffers::ServerBuffers;
use super::ids::ServerIds;
use super::reply::{self, Outcome};
use super::groups::{self, Groups};
use super::{registry, route, router};

#[path = "across.rs"]
mod across;

static IN_SHARED_SERVER: AtomicBool = AtomicBool::new(false);

/// The session id of the namespace's held EMPTY server (#798 step 3, #897
/// D): the hidden session a shared server keeps while it has no session and
/// `exit-empty` is off, or while a `start-server` list runs. It is registered
/// as the namespace's standby (`<ns>____warm__`, with a `.held` marker while
/// it holds), the form of an empty server the CLI already routes to (#734),
/// so `display -p`, `show -g`, `set -g`, `ls` and `kill-server` reach it. It
/// has no window and never takes an id from the data dir's session counter.
const HELD_SID: usize = usize::MAX;

/// How long a `start-server` list holds the empty server whatever
/// `exit-empty` says, if its CLI never says it is done (`release`).
const HOLD_PIN: Duration = Duration::from_secs(60);

/// How long the held server stays after its last request once a session
/// exists (`held_last_request`).
const HELD_LINGER: Duration = Duration::from_secs(2);

/// How long the held server stays once nothing holds it (`held_ending_since`).
const HELD_END_GRACE: Duration = Duration::from_millis(250);

/// tmux's error for a command that needs a session on a server with none.
const NO_CURRENT_TARGET: &str = "no current target";

/// True inside the shared server process.
pub(crate) fn in_shared_server() -> bool {
    IN_SHARED_SERVER.load(Ordering::Relaxed)
}

/// Set once a session of this server has run the startup config's commands
/// (`start_startup_config_job`). tmux runs the config once, when the server
/// starts, so only the first session made keeps and runs them.
static STARTUP_CONFIG_RAN: AtomicBool = AtomicBool::new(false);

/// True inside the shared server until a session has run the startup
/// config's commands (see `shared::startup_config_keeps_commands`).
pub(crate) fn startup_config_pending() -> bool {
    in_shared_server() && !STARTUP_CONFIG_RAN.load(Ordering::Acquire)
}

/// Start the source job for the commands the startup config kept, as the per
/// session server does once its first window exists (`server::mod`
/// `start_startup_config_job`, issue #842): each command goes to this
/// session's listener, each config line back to the loop, its warnings join
/// `config_warnings` when it ends. Only the server's first session gets here.
fn start_startup_config_job(app: &mut AppState) {
    STARTUP_CONFIG_RAN.store(true, Ordering::Release);
    let lines = std::mem::take(&mut app.startup_source_lines);
    // As the per session server: base-index moves the windows made so far
    // only while the startup config still runs (#1164).
    app.startup_numbering = false;
    if lines.is_empty() {
        return;
    }
    if let (Some(port), Some(tx)) = (app.control_port, app.control_tx.clone()) {
        if super::source::spawn_startup_job(port, app.session_key.clone(), tx, lines) {
            app.source_jobs_running += 1;
            app.startup_numbering = true;
        }
    }
}

thread_local! {
    static ON_LOOP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// True on the shared server's loop thread: the thread every session's
/// requests, hooks and timers run on. Anything here that waits for the loop
/// to serve a request waits on itself.
pub(crate) fn on_loop_thread() -> bool {
    ON_LOOP.with(|c| c.get())
}

/// When this server let a connection thread start a session for a binding or
/// the prompt (`check_server_start`): the `psmux server -s NAME` process that
/// start spawns is accepted on the control listener only against one of these
/// (`forwarded-session`), so any other per session server process started
/// under the shared switch (a standby refill, a hand typed `psmux server`)
/// is still refused at its own entry, as step 1 has it.
static EXPECTED_FORWARDS: std::sync::Mutex<Vec<Instant>> = std::sync::Mutex::new(Vec::new());

/// How long a start a connection thread was allowed waits for its process
/// (the thread itself gives up on the session's files after 5 s).
const FORWARD_TTL: Duration = Duration::from_secs(6);

pub(crate) fn expect_forward() {
    if let Ok(mut v) = EXPECTED_FORWARDS.lock() {
        v.retain(|t| t.elapsed() < FORWARD_TTL);
        v.push(Instant::now());
    }
}

/// How many session starts this process expects to be handed (tests only).
#[cfg(test)]
pub(crate) fn pending_forwards() -> usize {
    EXPECTED_FORWARDS.lock().map(|v| v.len()).unwrap_or(0)
}

fn take_forward() -> bool {
    let Ok(mut v) = EXPECTED_FORWARDS.lock() else { return false };
    v.retain(|t| t.elapsed() < FORWARD_TTL);
    if v.is_empty() {
        return false;
    }
    v.remove(0);
    true
}

/// `kill-session -g` (#798): the sessions whose kill asked for the whole
/// group, by name, with when it was asked. The per session handler and the
/// in server arm end the one session as before (`Flow::EndSession`); when the
/// loop sees that end it also ends every other member of the session's group
/// (`end_group_members`), as tmux's cmd-kill-session.c does. A mark nobody
/// used (the kill was refused) lapses after `GROUP_KILL_TTL`.
static GROUP_KILLS: std::sync::Mutex<Vec<(String, Instant)>> = std::sync::Mutex::new(Vec::new());
const GROUP_KILL_TTL: Duration = Duration::from_secs(5);

pub(crate) fn mark_group_kill(name: &str) {
    if let Ok(mut v) = GROUP_KILLS.lock() {
        v.retain(|(s, t)| s != name && t.elapsed() < GROUP_KILL_TTL);
        v.push((name.to_string(), Instant::now()));
    }
}

fn take_group_kill(name: &str) -> bool {
    let Ok(mut v) = GROUP_KILLS.lock() else { return false };
    let found = v.iter().any(|(s, t)| s == name && t.elapsed() < GROUP_KILL_TTL);
    v.retain(|(s, t)| s != name && t.elapsed() < GROUP_KILL_TTL);
    found
}

thread_local! {
    /// The session whose listener this connection thread serves
    /// (`serve_session_connection`), for a `kill-session -g` without `-t`
    /// that the protocol handler runs on it.
    static CONNECTION_SESSION: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// The session id and server state of the connection this thread hands
    /// to the protocol handler without reading its lines first (an attached
    /// client's), for `spread_connection_line`. None on every other thread,
    /// and always in a per session server.
    static CONNECTION_SPREAD: std::cell::RefCell<Option<(usize, Arc<Globals>)>> = const { std::cell::RefCell::new(None) };
    /// Whether CONNECTION_SPREAD is set: the one read the protocol handler's
    /// call pays on every other thread.
    static CONNECTION_SPREADS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// True only on a shared server thread serving an attached client.
pub(crate) fn connection_spreads() -> bool {
    CONNECTION_SPREADS.with(|c| c.get())
}

/// Mark this thread as serving session `sid`'s attached client.
fn mark_connection_spreads(sid: usize, globals: &Arc<Globals>) {
    CONNECTION_SPREAD.with(|c| *c.borrow_mut() = Some((sid, globals.clone())));
    CONNECTION_SPREADS.with(|c| c.set(true));
}

/// A command line an attached client sent (its command prompt, a key
/// binding's line), called by the protocol handler before it runs the line.
/// tmux keeps one server and one global option table, so a server wide write
/// (`router::global_writes`: `set -s`, `set -g`, `setw -g`, `set-hook -g`,
/// `setenv -g`, `bind`) made in session A is what B reads too. A one shot
/// line gets this on the listener (`serve_session_connection`) and a hook's
/// in `spread_hook_writes`; an attached client's connection goes to the
/// handler unread, so `set -g @g yes` typed at A's prompt stayed in A. The
/// line is spread as the listener spreads it, to every other session,
/// waiting for the deliveries; the handler then runs it as before. A `set`
/// whose `-t` names another session is left alone: the handler forwards it
/// to that session's listener (`forward_line_to_sibling`), which spreads it,
/// and spreading it here as well ran an append (`set -ga`) twice. No op off
/// a shared server connection thread.
pub(crate) fn spread_connection_line(line: &str) {
    let Some((sid, globals)) = CONNECTION_SPREAD.with(|c| c.borrow().clone()) else { return };
    if sibling_peer(&globals, sid, line).is_some()
        && matches!(
            crate::commands::parse_command_line(line).first().map(String::as_str),
            Some("set-option" | "set")
        )
    {
        return;
    }
    apply_global_writes(line, sid, &globals);
}

/// `kill-session -g` on a connection (connection.rs arm, an attached
/// client's binding or prompt): mark the session it ends, `-t`'s exact name
/// (the arm looks the target up by its exact registry name) or this
/// connection's own session.
pub(crate) fn note_group_kill_on_connection(words: &[String]) {
    let Some((name, args)) = words.split_first() else { return };
    if !matches!(name.as_str(), "kill-session" | "kill-ses") || !groups::kill_session_wants_group(args) {
        return;
    }
    let target = match groups::kill_session_target(args) {
        Some(t) => Some(crate::cli::strip_exact_match_prefix(groups::target_spec(&t)).to_string()),
        None => CONNECTION_SESSION.with(|c| c.borrow().clone()),
    };
    if let Some(t) = target.filter(|t| !t.is_empty()) {
        mark_group_kill(&t);
    }
}

/// A one shot `kill-session -g` line served for session `sid` (after
/// `sibling_peer` routed it): mark that session when the line's target is it
/// (no `-t`, or a `-t` naming it), so a target that names nothing leaves no
/// mark behind.
fn note_group_kill_line(globals: &Globals, sid: usize, line: &str) {
    let parts = crate::config::split_chained_commands_pub(line.trim());
    if parts.len() != 1 {
        return;
    }
    let words = crate::commands::parse_command_line(&parts[0]);
    let Some((name, args)) = words.split_first() else { return };
    if !matches!(name.as_str(), "kill-session" | "kill-ses") || !groups::kill_session_wants_group(args) {
        return;
    }
    let Ok(peers) = globals.peers.read() else { return };
    let Some(own) = peers.iter().find(|p| p.sid == sid) else { return };
    let names_sid = match groups::kill_session_target(args) {
        None => true,
        Some(t) => {
            let refs: Vec<route::SessionRef<'_>> = peers
                .iter()
                .map(|p| route::SessionRef { sid: p.sid, name: &p.name, base: &p.base })
                .collect();
            route::find_session(groups::target_spec(&t), &refs) == Some(sid)
        }
    };
    if names_sid {
        mark_group_kill(&own.name);
    }
}

thread_local! {
    /// Starts asked for on the loop thread (a hook's, binding's or the
    /// prompt's new-session), each with the session it came from and, for
    /// `new-session -t`, the group target, and whether a hook's command
    /// asked (tmux runs those with CMDQ_STATE_NOHOOKS, so the session they
    /// make fires no session-created).
    static HOOK_STARTS: std::cell::RefCell<Vec<(usize, NewSessionArgs, Option<String>, bool)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn queue_start(hook_sid: usize, args: NewSessionArgs) {
    let no_hooks = crate::commands::hooks_suppressed();
    HOOK_STARTS.with(|q| q.borrow_mut().push((hook_sid, args, None, no_hooks)));
}

/// `queue_start` for `new-session -t GROUP` (#798): the session joins the
/// group when the loop makes it.
pub(crate) fn queue_grouped_start(hook_sid: usize, args: NewSessionArgs, group: String) {
    let no_hooks = crate::commands::hooks_suppressed();
    HOOK_STARTS.with(|q| q.borrow_mut().push((hook_sid, args, Some(group), no_hooks)));
}

#[cfg(test)]
pub(crate) fn queued_starts() -> usize {
    HOOK_STARTS.with(|q| q.borrow().len())
}

thread_local! {
    /// (session, line, whether a hook's command queued it: tmux runs those
    /// with hooks off, CMDQ_STATE_NOHOOKS).
    static OTHER_SESSION_LINES: std::cell::RefCell<Vec<(String, String, bool)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static PORTED_SESSIONS: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static LOOP_GLOBALS: std::cell::RefCell<Option<Arc<Globals>>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn queue_other_session_line(app: &AppState, parts: &[&str], cmd: &str) -> bool {
    let crate::commands::OtherSessionDecision::Other {
        name, key, line, ..
    } = crate::commands::decide_other_session(app, parts, cmd)
    else {
        return false;
    };
    // #798 round 23: a move between two sessions is the loop's to do
    // (`across`), from the session the command runs in, so it goes to this
    // session's own listener with its source named.
    if let (Some(own_line), Some(port)) = (
        across::with_own_source(&line, &app.session_name, valid_marked_pane(app)),
        app.control_port,
    ) {
        let _ = crate::session::send_control_to_port(port, &format!("{}
", own_line), &app.session_key);
        return true;
    }
    let direct = direct_run_line(&line, &name) && peer_known(&name, &key);
    if !PORTED_SESSIONS.with(|ported| admit(&mut ported.borrow_mut(), &name, direct)) {
        return false;
    }
    let no_hooks = crate::commands::hooks_suppressed();
    OTHER_SESSION_LINES.with(|q| q.borrow_mut().push((name, line, no_hooks)));
    true
}

/// `CtrlReq::ForwardToOtherSession` in the shared server: a `set` line an
/// attached client sends (its command prompt, a binding's line) whose `-t`
/// names another session of this server (connection.rs
/// `forwarded_set_to_other_session`). The per session server sends such a
/// line to the named session's listener (`commands::route_to_other_session`);
/// the shared server refused the request, so the connection ran the line in
/// the client's own session and `set -s -t B: user-keys[0] "\e[99~"` typed
/// in A never reached B (#1014 case 3). The line goes to that session's
/// listener here too, where it is routed, checked and its server wide writes
/// spread like any line arriving there, but from a thread of its own: the
/// loop thread must not wait for a listener whose handler needs the loop.
/// Ok(false): the line is this session's; Ok(true): sent; Err: tmux's error.
pub(crate) fn forward_line_to_sibling(app: &AppState, line: &str) -> Result<bool, String> {
    let words = crate::commands::parse_command_line(line);
    let parts: Vec<&str> = words.iter().map(String::as_str).collect();
    if parts.is_empty() {
        return Ok(false);
    }
    let (port, key, line) = match crate::commands::decide_other_session(app, &parts, line) {
        crate::commands::OtherSessionDecision::Local => return Ok(false),
        crate::commands::OtherSessionDecision::Refused(msg) => return Err(msg),
        crate::commands::OtherSessionDecision::Other { port, key, line, .. } => (port, key, line),
    };
    let header = crate::commands::nohooks_header();
    thread::spawn(move || {
        let address = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port));
        let Ok(mut s) = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(2)) else {
            return;
        };
        let _ = s.set_nodelay(true);
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = write!(s, "AUTH {}\n{}{}\n", key, header, line);
        let _ = s.flush();
        // No half-close (NO CLIENT HALF-CLOSE in session.rs): the handler
        // closes this one shot connection once the line has run.
        let mut sink = [0u8; 4096];
        while let Ok(k) = io::Read::read(&mut s, &mut sink) {
            if k == 0 {
                break;
            }
        }
    });
    Ok(true)
}

/// The marked pane's id while that pane still exists in `app`.
fn valid_marked_pane(app: &AppState) -> Option<usize> {
    app.marked_pane
        .map(|(_, id)| id)
        .filter(|id| crate::tree::find_pane_by_id_global(app, *id).is_some())
}

pub(crate) fn admit(ported: &mut Vec<String>, name: &str, direct: bool) -> bool {
    if ported.iter().any(|session| session == name) {
        return false;
    }
    if !direct {
        ported.push(name.to_string());
    }
    direct
}

fn peer_known(name: &str, key: &str) -> bool {
    let Some(globals) = LOOP_GLOBALS.with(|g| g.borrow().clone()) else {
        return false;
    };
    let Ok(peers) = globals.peers.read() else {
        return false;
    };
    peers.iter().any(|p| p.name == name && p.key == key)
}

pub(crate) fn direct_run_line(line: &str, name: &str) -> bool {
    let words = crate::commands::parse_command_line(line);
    if words.join(" ") != line || !words.iter().all(|word| plain_word(word)) {
        return false;
    }
    let Some((command, rest)) = words.split_first() else {
        return false;
    };
    if command != "set" && command != "set-option" {
        return false;
    }
    let Some((unset, operands)) = session_set_operands(rest, &format!("{name}:")) else {
        return false;
    };
    let Some(option_name) = operands.first().and_then(|option| option.strip_prefix('@')) else {
        return false;
    };
    let named = !option_name.is_empty()
        && option_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && option_name != "plugin";
    let wanted = if unset { 1 } else { 2 };
    named && operands.len() == wanted
}

fn plain_word(word: &str) -> bool {
    !word.is_empty()
        && !word
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | ';' | '\\' | '#'))
}

fn session_set_operands<'a>(words: &'a [String], target: &str) -> Option<(bool, Vec<&'a str>)> {
    let mut targets = 0;
    let mut unset = false;
    let mut operands = Vec::new();
    let mut words = words.iter().map(String::as_str);
    while let Some(word) = words.next() {
        if !word.starts_with('-') {
            operands.push(word);
            continue;
        }
        if !operands.is_empty() {
            return None;
        }
        match word {
            "-t" if words.next() == Some(target) => targets += 1,
            "-q" => {}
            "-u" => unset = true,
            _ => return None,
        }
    }
    (targets == 1).then_some((unset, operands))
}

#[cfg_attr(not(test), allow(dead_code))]
fn drain_other_session_lines(
    sessions: &mut BTreeMap<usize, Session>,
    ended: &mut Vec<(usize, &'static str)>,
    mut run: impl FnMut(&mut Session, &str) -> Flow,
) {
    drain_other_session_lines_by_sid(sessions, ended, |all, sid, line| match all.get_mut(&sid) {
        Some(s) => run(s, line),
        None => Flow::Continue,
    });
}

/// `drain_other_session_lines` for a runner that needs the whole session
/// map (a grouped session's line runs with its group's windows lent).
fn drain_other_session_lines_by_sid(
    sessions: &mut BTreeMap<usize, Session>,
    ended: &mut Vec<(usize, &'static str)>,
    mut run: impl FnMut(&mut BTreeMap<usize, Session>, usize, &str) -> Flow,
) {
    PORTED_SESSIONS.with(|ported| ported.borrow_mut().clear());
    let lines = OTHER_SESSION_LINES.with(|q| std::mem::take(&mut *q.borrow_mut()));
    for (name, line, no_hooks) in lines {
        let found = sessions
            .iter()
            .find(|(sid, s)| s.app.session_name == name && !ended.iter().any(|(e, _)| e == *sid))
            .map(|(sid, _)| *sid);
        let Some(sid) = found else {
            log_hook_start(&format!(
                "a hook's line for session {name} dropped: the session is gone"
            ));
            continue;
        };
        let _scope = no_hooks.then(crate::commands::NoHooksScope::enter);
        if run(sessions, sid, &line) == Flow::EndSession {
            ended.push((sid, "panic"));
        }
    }
}

fn run_other_session_lines(
    sessions: &mut BTreeMap<usize, Session>,
    groups: &Groups,
    ended: &mut Vec<(usize, &'static str)>,
    ids: &mut ServerIds,
    bufs: &mut ServerBuffers,
    ns: &Option<String>,
) {
    drain_other_session_lines_by_sid(sessions, ended, |all, sid, line| {
        run_in(all, groups, sid, ids, bufs, ns, true, |app, lp| run_line(app, lp, line)).unwrap_or(Flow::Continue)
    });
}

fn run_line(app: &mut AppState, lp: &mut SessionLoop, line: &str) -> io::Result<Flow> {
    if router::first_unsupported_aliased(line, |name| alias_of(&lp.aliases, name)).is_some() {
        return Ok(Flow::Continue);
    }
    let mut restore = lp.temp_focus_restore.take();
    temp_target::restore_temp_focus(app, &mut restore);
    lp.temp_focus_restore = restore;
    let _ = crate::commands::execute_command_string(app, line);
    lp.state_dirty = true;
    lp.meta_dirty = true;
    Ok(Flow::Continue)
}

pub(crate) fn prepare_hook_start(
    args: &mut NewSessionArgs,
    hook_cwd: Option<&std::path::Path>,
) -> Result<(), String> {
    if let Some(dir) = args.start_dir.as_deref() {
        if std::path::Path::new(dir).is_absolute() {
            return Ok(());
        }
    }
    let base = match hook_cwd {
        Some(dir) if dir.is_absolute() && dir.is_dir() => dir,
        Some(dir) => {
            return Err(format!(
                "new-session: the hook session's start directory is not usable: {}",
                dir.display()
            ))
        }
        None => return Err("new-session: the hook session has no start directory".to_string()),
    };
    if let Some(dir) = args.start_dir.take() {
        args.start_dir = Some(base.join(dir).to_string_lossy().into_owned());
    }
    args.cwd = Some(base.to_string_lossy().into_owned());
    Ok(())
}

/// The control reply to a `forwarded-session` nothing expected.
pub(crate) const FORWARD_NOT_EXPECTED: &str = "no session start is expected";

/// The session whose request is running, for the panic hook's report.
static CURRENT: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// What a request asks the loop to do once it has run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Flow {
    Continue,
    /// End this session (kill-session, destroy-unattached).
    EndSession,
    /// End the server. `scoped_all` is an attached client's kill-server
    /// (`Some(-a)`), which also ends the other servers of the namespace.
    KillServer { scoped_all: Option<bool> },
}

/// run_server's per session loop locals, kept per session.
pub(crate) struct SessionLoop {
    pub state_dirty: bool,
    pub meta_dirty: bool,
    pub echo_pending_until: Option<Instant>,
    pub temp_focus_restore: Option<temp_target::SavedFocus>,
    pub dump_state_seen_full: HashSet<u64>,
    pub frame: super::frame::FrameCache,
    /// Attached (persistent) clients of this session: the only receivers of
    /// its pushed frames.
    pub clients: HashSet<u64>,
    /// PERSISTENT connections of this session that asked for a frame
    /// (`dump-state`) without attaching: run_server pushes to every frame
    /// receiver of its process, so they are pushed this session's frames
    /// too. Left when the connection closes (its ClientDetach).
    pub viewers: HashSet<u64>,
    /// The key (`types::frame_key`) of the last frame each receiver was
    /// given: a byte for byte copy is not pushed again (#232 follow up, as
    /// `types::frame_owed` does for run_server's receivers).
    pub pushed_keys: std::collections::HashMap<u64, u64>,
    pub last_push: Instant,
    /// The session's command aliases: the same table as `app.command_aliases`,
    /// which its connection threads read (run_server's `shared_aliases`).
    pub aliases: Aliases,
    /// Set by the rename-session arm (#798 round 22): `run_request` moves
    /// the session's name guard and peer entry onto its new name.
    pub renamed: bool,
    /// Requests that arrived while a paste waited for a busy clipboard
    /// (copied from run_server's `held_behind_paste`, #428): they run in
    /// order once the paste is done, so typed keys never overtake it.
    held_behind_paste: Vec<CtrlReq>,
    /// This session's `cursor-style` and `cursor-blink` (`cursor_env`): put
    /// in the process environment while it runs, kept here between.
    pub cursor_env: super::cursor_env::CursorEnv,
    last_alert_check: Instant,
    last_reap: Instant,
    last_registry_check: Instant,
}

type Aliases = crate::command_alias::SharedAliases;


impl SessionLoop {
    pub(super) fn new(aliases: Aliases) -> Self {
        let now = Instant::now();
        SessionLoop {
            aliases,
            state_dirty: true,
            meta_dirty: true,
            echo_pending_until: None,
            temp_focus_restore: None,
            dump_state_seen_full: HashSet::new(),
            frame: super::frame::FrameCache::new(),
            clients: HashSet::new(),
            viewers: HashSet::new(),
            pushed_keys: std::collections::HashMap::new(),
            last_push: now,
            renamed: false,
            held_behind_paste: Vec::new(),
            cursor_env: super::cursor_env::baseline(),
            last_alert_check: now,
            last_reap: now,
            last_registry_check: now,
        }
    }
}

struct Session {
    app: AppState,
    lp: SessionLoop,
    /// The directory a pane of this session starts in when no `-c` says
    /// otherwise: the session's `-c`, or the directory the creating CLI ran in.
    cwd: Option<std::path::PathBuf>,
    port: u16,
    stop: Arc<AtomicBool>,
    _guard: Option<crate::platform::SessionMutex>,
}

use super::router::NewSessionArgs;

enum ControlCmd {
    NewSession(Box<NewSessionArgs>),
    /// `new-session -t TARGET` (#798 stage 3): a session that joins a group.
    NewGroupedSession(Box<NewSessionArgs>, String),
    Ping,
    /// `pane-session N` (round 24): the sessions that hold pane `%N` now, so
    /// a CLI typed in a pane that moved goes where the pane is (tmux finds
    /// the current pane from TMUX_PANE, cmd-find.c).
    PaneSession(usize),
    /// `hold` (#798 step 3): a `start-server` is about to run its list; with
    /// no session, the held empty server is made (if it is not there) and
    /// kept until `release`, whatever `exit-empty` says, as tmux's server
    /// runs a client's whole command list before it looks at exit-empty.
    Hold,
    /// `release`: the `start-server` list is done; from now on the empty
    /// server stays only while `exit-empty` is off.
    Release,
}

enum Msg {
    Req(usize, CtrlReq),
    Wake,
    Control(ControlCmd, mpsc::Sender<Outcome>),
}

/// How a connection thread reaches another session of the server: for
/// applying a server wide write (`router::is_global_write`) to every session.
#[derive(Clone)]
struct Peer {
    sid: usize,
    name: String,
    key: String,
    /// The registry base, for a target that names it (`route`).
    base: String,
    /// The session's request channel and alias table: a command line whose
    /// target names this session runs on its handler with these (`route`).
    tx: mpsc::Sender<CtrlReq>,
    aliases: Aliases,
    /// The session's job identity (`job_identity`): a line routed here runs
    /// its jobs as this session, not as the listener's.
    identity: Arc<Vec<(String, String)>>,
}

/// Deliver one server wide write straight to a session's own handler, with
/// that session's request channel and aliases, and wait for the reply or a
/// read timeout. It does not pass the listener, so the delivery itself is
/// neither routed nor propagated again. It is skipped when the aliases at this
/// check expand the line to a refused command, or when its connection cannot
/// be made.
fn deliver(p: &Peer, line: &str) {
    if router::first_unsupported_aliased(line, |name| alias_of(&p.aliases, name)).is_some() {
        return;
    }
    let Ok((inner, mut s)) = loopback_pair() else {
        return;
    };
    {
        let tx = p.tx.clone();
        let key = p.key.clone();
        let aliases = p.aliases.clone();
        let identity = p.identity.clone();
        thread::spawn(move || {
            crate::commands::set_connection_job_env(Some(identity));
            connection::handle_connection(inner, tx, &key, aliases)
        });
    }
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    // A hook's write stays a hook's there (commands::NOHOOKS_LINE).
    let _ = write!(s, "AUTH {}\n{}{}\n", p.key, crate::commands::nohooks_header(), line);
    let _ = s.flush();
    // No half-close: see NO CLIENT HALF-CLOSE in session.rs. The handler
    // closes this one-shot connection once the command has run.
    let mut sink = [0u8; 4096];
    while let Ok(k) = io::Read::read(&mut s, &mut sink) {
        if k == 0 {
            break;
        }
    }
}

/// What every session's connection threads share about the server.
#[derive(Default)]
struct Globals {
    peers: std::sync::RwLock<Vec<Peer>>,
    /// Server wide writes so far, each with the id of the session that made
    /// it (which applied it itself), replayed on every session created later.
    /// A writer appends AND queues its deliveries (`queue_deliveries`) while
    /// holding this lock, and reads the peers under it, so the delivery queue
    /// keeps the order of this list and a session that becomes a peer gets
    /// every write exactly once (`join_peers`).
    replay: std::sync::Mutex<Vec<(usize, String)>>,
    /// The one thread that delivers server wide writes to the other sessions,
    /// in the order they were made (#798 round 26: one thread per hook
    /// command delivered `set -ga @o 1 ; set -ga @o 2` in any order).
    deliveries: std::sync::Mutex<Option<mpsc::Sender<Delivery>>>,
}

/// A job for the delivery thread: these lines to these sessions, then `done`.
type Delivery = (Vec<Peer>, Vec<String>, Box<dyn FnOnce() + Send>);

/// Queue `writes` for `peers` on the server's delivery thread (started on
/// first use); `done` runs on that thread once all of them were delivered,
/// so it must not wait for a later delivery. Callers hold `globals.replay`.
fn queue_deliveries(globals: &Globals, peers: Vec<Peer>, writes: Vec<String>, done: Box<dyn FnOnce() + Send>) {
    let Ok(mut q) = globals.deliveries.lock() else { return done() };
    let tx = q.get_or_insert_with(|| {
        let (tx, rx) = mpsc::channel::<Delivery>();
        thread::spawn(move || {
            for (peers, writes, done) in rx {
                for p in &peers {
                    for w in &writes {
                        deliver(p, w);
                    }
                }
                done();
            }
        });
        tx
    });
    if let Err(mpsc::SendError((_, _, done))) = tx.send((peers, writes, done)) {
        done();
    }
}

/// Wait (from a thread that is not the loop) until every delivery queued so
/// far was made, or 30 s.
fn flush_deliveries(globals: &Globals) {
    let (done_tx, done_rx) = mpsc::channel::<()>();
    {
        let Ok(_r) = globals.replay.lock() else { return };
        queue_deliveries(globals, Vec::new(), Vec::new(), Box::new(move || {
            let _ = done_tx.send(());
        }));
    }
    let _ = done_rx.recv_timeout(Duration::from_secs(30));
}

/// Record `writes`, made by session `origin`, for sessions made later, and
/// queue them for every other session that is a peer now. Returns how many
/// peers they were queued for.
fn record_and_queue(globals: &Globals, origin: usize, writes: Vec<String>, done: Box<dyn FnOnce() + Send>) -> usize {
    let Ok(mut r) = globals.replay.lock() else {
        done();
        return 0;
    };
    r.extend(writes.iter().map(|w| (origin, w.clone())));
    // One line per spread write (PSMUX_SERVER_DEBUG=1): how a test proves a
    // write made once is spread once, whichever route it came by.
    for w in &writes {
        crate::debug_log::server_log("shared-spread", &format!("from session {}: {}", origin, w));
    }
    let others: Vec<Peer> = globals
        .peers
        .read()
        .map(|p| p.iter().filter(|p| p.sid != origin).cloned().collect())
        .unwrap_or_default();
    let n = others.len();
    queue_deliveries(globals, others, writes, done);
    drop(r);
    n
}

thread_local! {
    /// Set while this connection thread's `OK` was already written by
    /// `serve_session_connection` (#798 step 2b): the protocol handler and
    /// `refuse` must not write a second one. False on every thread of a per
    /// session server.
    static PRE_ACKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread's connection was answered `OK` already, clearing it.
/// connection.rs asks once per connection, after a good AUTH.
pub(crate) fn take_pre_acked() -> bool {
    PRE_ACKED.with(|c| c.replace(false))
}

/// `psmux server --shared-server [-L ns]`. Never returns.
pub(crate) fn run_from_args() -> ! {
    let args: Vec<String> = std::env::args().collect();
    let ns = args.iter().position(|a| a == "-L").and_then(|i| args.get(i + 1)).map(|n| crate::session::namespace_key(n));
    run(ns)
}

fn random_key() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h = RandomState::new().build_hasher();
    h.write_u64(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64,
    );
    h.write_u64(std::process::id() as u64);
    format!("{:016x}", h.finish())
}

#[cfg(windows)]
fn clear_inherit_socket(s: &impl std::os::windows::io::AsRawSocket) {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetHandleInformation(h: *mut core::ffi::c_void, mask: u32, flags: u32) -> i32;
    }
    unsafe {
        SetHandleInformation(s.as_raw_socket() as *mut core::ffi::c_void, 1, 0);
    }
}
#[cfg(not(windows))]
fn clear_inherit_socket<T>(_s: &T) {}

/// The kernel object name of a namespace's one shared server lock (#897 C).
///
/// It must never equal a per session server's lock. Those are
/// `Local\psmux-session-<tag>-<base>` (platform.rs `session_mutex_name`), and
/// a base is `<ns>__<session>` with almost any session name, so ANY name built
/// under that prefix can be taken by some session: `<ns>@shared-server`, the
/// name step 2 used, is the lock of the per session session `y@shared-server`
/// in `-L x` when this server's namespace is `x__y`, and this server then
/// exited at start while the CLI waited 15 s for its marker. This prefix is
/// one no per session lock can have. The namespace part follows the marker's
/// naming (`default`, `L-<ns>`), with `%`, `\` and `/` escaped (a `\` is not
/// allowed in a kernel object name) so two namespaces never share a name.
fn namespace_lock_name(ns: Option<&str>, data_root_tag: &str) -> String {
    let part = match ns {
        None => "default".to_string(),
        Some(n) => format!(
            "L-{}",
            n.replace('%', "%25").replace('\\', "%5C").replace('/', "%2F")
        ),
    };
    format!("Local\\psmux-shared-server-{}-{}", data_root_tag, part)
}

/// The held namespace lock: a named mutex owned for the server's lifetime,
/// with the per session lock's semantics (platform.rs
/// `acquire_session_mutex`): owned, or abandoned by a server that died, means
/// this process may run; held by a live process means it must exit; a
/// failure of the call itself fails open.
struct NamespaceLock {
    #[cfg(windows)]
    handle: *mut core::ffi::c_void,
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(attrs: *const core::ffi::c_void, initial_owner: i32, name: *const u16) -> *mut core::ffi::c_void;
    fn WaitForSingleObject(h: *mut core::ffi::c_void, ms: u32) -> u32;
    fn ReleaseMutex(h: *mut core::ffi::c_void) -> i32;
    fn CloseHandle(h: isize) -> i32;
}

impl NamespaceLock {
    #[cfg(windows)]
    fn acquire(name: &str) -> Option<NamespaceLock> {
        const WAIT_TIMEOUT: u32 = 0x0000_0102;
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
            if h.is_null() {
                return Some(NamespaceLock { handle: std::ptr::null_mut() });
            }
            if WaitForSingleObject(h, 0) == WAIT_TIMEOUT {
                CloseHandle(h as isize);
                return None;
            }
            Some(NamespaceLock { handle: h })
        }
    }

    #[cfg(not(windows))]
    fn acquire(_name: &str) -> Option<NamespaceLock> {
        Some(NamespaceLock {})
    }
}

#[cfg(windows)]
impl Drop for NamespaceLock {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                ReleaseMutex(self.handle);
                CloseHandle(self.handle as isize);
            }
        }
    }
}

fn namespace_label(ns: &Option<String>) -> String {
    match ns {
        Some(n) => format!("shared-server -L {}", crate::session::namespace_label(n)),
        None => "shared-server".to_string(),
    }
}

fn run(ns: Option<String>) -> ! {
    IN_SHARED_SERVER.store(true, Ordering::Relaxed);
    ON_LOOP.with(|c| c.set(true));
    // The cursor options the server started with, before any session's
    // config writes them (`cursor_env`).
    super::cursor_env::init_baseline();
    let _ = crate::format::JOB_CONTEXT.set(capture_job_context);
    #[cfg(windows)]
    crate::platform::mouse_inject::SERVER_PROCESS.store(true, Ordering::Relaxed);
    // copied from server/mod.rs run_server (4681f566): every pane parser of
    // this server reads a C0 control the inbox conhost sends as the one
    // column cell it is (#972), and on Windows 10 a C1 control too and its
    // CSI 25 l / h cursor writes. Unset, a shared server's panes ran SI as a
    // control and a repaint landed a column short.
    #[cfg(windows)]
    vt100::set_conhost_c0_cells_default(!crate::input::pane_host_is_supplied());
    #[cfg(windows)]
    vt100::set_conhost_win10_default(
        !crate::input::pane_host_is_supplied()
            && crate::ssh_input::windows_build_number().is_some_and(|b| b < 22000),
    );
    let label = namespace_label(&ns);
    {
        // Log only: a caught panic ends one session (see `run_request`), and
        // removing registry files here, as run_server's hook does, would
        // unpublish every session of the server.
        let label = label.clone();
        std::panic::set_hook(Box::new(move |info| {
            let current = CURRENT.lock().map(|g| g.clone()).unwrap_or_default();
            let bt = std::backtrace::Backtrace::force_capture();
            append_data_dir_report(
                "crash.log",
                &label,
                &format!("session {current:?}: {info}\n\nBacktrace:\n{bt}"),
            );
        }));
    }
    crate::platform::clear_inherited_ctrl_c_ignore();
    install_console_ctrl_handler();
    let _ = SERVER_NAMESPACE.set(ns.clone());
    let _ = crate::socket_path::server_recorded_path(ns.as_deref());
    let priority = crate::platform::resolve_priority(None, true);
    crate::platform::set_process_priority(&priority);

    // One shared server per namespace and data directory.
    let _server_guard = match NamespaceLock::acquire(&namespace_lock_name(ns.as_deref(), &crate::paths::data_root_tag())) {
        Some(g) => g,
        None => std::process::exit(0),
    };
    let dir = crate::paths::psmux_dir();
    let _ = std::fs::create_dir_all(&dir);

    let (msg_tx, msg_rx) = mpsc::channel::<Msg>();
    // The pane parsers wake "the server loop" through one process wide
    // sender; here it wakes this loop.
    {
        let (wtx, wrx) = mpsc::channel::<CtrlReq>();
        crate::types::set_wake_sender(wtx);
        let fwd = msg_tx.clone();
        thread::spawn(move || {
            for _ in wrx {
                if fwd.send(Msg::Wake).is_err() {
                    break;
                }
            }
        });
    }

    // The control listener: where a CLI asks this server for a new session.
    let control = match TcpListener::bind(("127.0.0.1", 0)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("psmux: shared server: {e}");
            std::process::exit(1);
        }
    };
    let control_port = control.local_addr().map(|a| a.port()).unwrap_or(0);
    let control_key = random_key();
    let pid = std::process::id();
    let marker_path = registry::marker_path(ns.as_deref());
    let marker = registry::Marker {
        pid,
        creation: crate::platform::process_kill::process_creation_time(pid).unwrap_or(0),
        port: control_port,
        key: control_key.clone(),
    };
    let globals: Arc<Globals> = Arc::new(Globals::default());
    LOOP_GLOBALS.with(|g| *g.borrow_mut() = Some(globals.clone()));
    {
        let tx = msg_tx.clone();
        let key = control_key.clone();
        let globals = globals.clone();
        thread::spawn(move || {
            for conn in control.incoming() {
                let Ok(stream) = conn else { continue };
                clear_inherit_socket(&stream);
                let tx = tx.clone();
                let key = key.clone();
                let globals = globals.clone();
                thread::spawn(move || serve_control(stream, &key, tx, &globals));
            }
        });
    }
    // The marker is what a client waits for, as the .port file is for a server
    // of its own session, so the test faults of run_server sit around it here.
    #[cfg(debug_assertions)]
    startup_fault_delay("PSMUX_TEST_PORTFILE_DELAY_MS");
    if let Err(e) = registry::write_marker(&marker_path, &marker) {
        eprintln!("psmux: shared server: cannot write {}: {e}", marker_path.display());
        std::process::exit(1);
    }
    #[cfg(debug_assertions)]
    if std::env::var_os("PSMUX_TEST_DIE_AFTER_PORTFILE").is_some() {
        std::process::exit(3);
    }

    let pty_system = native_pty_system();
    let mut ids = ServerIds::new();
    // One set of paste buffers for every session, as tmux (#925).
    let mut bufs = ServerBuffers::new();
    let mut sessions: BTreeMap<usize, Session> = BTreeMap::new();
    // Session groups (`new-session -t`): which sessions share windows.
    let mut groups = Groups::new();
    let mut had_session = false;
    // r27 (#370): when a new-session failed while the server held no
    // session. tmux's server, started by that new-session, then has no
    // session and exits, so the next client starts a fresh one with its own
    // config; this server waited 30 s and served the next new-session with
    // the failed start's config.
    let mut failed_start_at: Option<Instant> = None;
    // The windows the -CC clients last heard of, for %unlinked-window-*.
    let mut seen_windows: Option<WindowSeen> = None;
    let started = Instant::now();
    let mut last_client_activity = Instant::now();
    // #798 step 3: until when a `start-server` list holds the empty server
    // (`ControlCmd::Hold`), whether the held server's `.held` marker is
    // written, and the `exit-empty` of the last session that ended.
    let mut hold_pin: Option<Instant> = None;
    let mut held_marked = false;
    let mut last_exit_empty = true;
    // Since when the held server has had exit-empty on with no list holding
    // it: it ends a moment later, so the reply to the command that turned
    // it on (and the CLI's `session-info` barrier after a set) still goes
    // out, as tmux's client hears its command's result before the server
    // exits.
    let mut held_ending_since: Option<Instant> = None;
    // When the held server last got a request: once a session exists it
    // still serves the rest of a line already sent to it (an if-shell
    // branch `new-session -d -P ... ; display-message -p CREATED`, which
    // tmux runs to the end) and goes once it has been quiet a moment.
    let mut held_last_request = Instant::now();
    // When a real session first stood beside the held one: a line that made
    // the session after a slow step (an if-shell whose condition runs for
    // seconds) has its next command still to come.
    let mut held_superseded_since: Option<Instant> = None;

    loop {
        // Sessions to end after this pass, and why.
        let mut ended: Vec<(usize, &'static str)> = Vec::new();
        // pane-colours (#980), as at the top of run_server's loop: each
        // session pushes its panes' default palettes before any OSC 4 query
        // below is answered. One boolean test per session until the option
        // is set.
        ended.extend(
            for_each_holder_guarded(&mut sessions, &groups, |app, lp| {
                if crate::pane_colours::reconcile(app) {
                    lp.state_dirty = true;
                }
                // scroll-on-clear: the same, and nothing to redraw.
                crate::scroll_on_clear::reconcile(app);
                // cursor-colour: the same; a new colour to draw goes out with
                // a frame.
                if crate::cursor_colour::reconcile(app) {
                    lp.state_dirty = true;
                }
                // window-style and window-active-style, for the OSC 10 and
                // OSC 11 replies.
                crate::style_colours::reconcile(app);
                // Mode 2031: report a pane that turned light or dark.
                crate::pane_theme::send_updates(app);
            })
            .into_iter()
            .map(|sid| (sid, "panic")),
        );
        // A pane's OSC 52 query and a shell's OSC 133 marks, served by the
        // session that has the pane, and as a request of it: the reply and the
        // marks' hooks use the paste buffers, which a session holds only while
        // they are lent to it. Served in the pass above, a query got no reply
        // and a hook saw no buffers.
        for (sid, s) in sessions.iter_mut() {
            if groups.is_borrower(*sid)
                || !(crate::clipboard_read::waits_for(&s.app) || crate::shell_events::waits_for(&s.app))
            {
                continue;
            }
            let flow = run_request(s, &mut ids, &mut bufs, &ns, |app, lp| {
                crate::clipboard_read::serve(app, crate::clipboard_read::has_pane);
                if crate::shell_events::serve(app, crate::clipboard_read::has_pane) {
                    lp.state_dirty = true;
                    lp.meta_dirty = true;
                }
                Ok(Flow::Continue)
            });
            if matches!(flow, Flow::EndSession) {
                ended.push((*sid, "panic"));
            }
        }
        crate::clipboard_read::drop_orphans(|id| {
            sessions.values().any(|s| crate::clipboard_read::has_pane(&s.app, id))
        });
        crate::shell_events::drop_orphans(|id| {
            sessions.values().any(|s| crate::clipboard_read::has_pane(&s.app, id))
        });
        let data_ready = crate::types::PTY_DATA_READY.swap(false, Ordering::AcqRel);
        if data_ready {
            let cpr = crate::types::CPR_DATA_PENDING.swap(false, Ordering::AcqRel);
            let color = crate::types::COLOR_QUERY_PENDING.swap(false, Ordering::AcqRel);
            ended.extend(
                for_each_holder_guarded(&mut sessions, &groups, |app, lp| {
                    lp.state_dirty = true;
                    data_ready_work(app, cpr, color);
                })
                .into_iter()
                .map(|sid| (sid, "panic")),
            );
            // A grouped member that does not hold the windows shows the
            // same panes: it redraws too.
            for s in sessions.values_mut() {
                s.lp.state_dirty = true;
            }
        }
        if crate::types::DEVICE_REPLY_PENDING.swap(false, Ordering::AcqRel) {
            ended.extend(
                for_each_holder_guarded(&mut sessions, &groups, |app, _lp| device_reply_work(app))
                    .into_iter()
                    .map(|sid| (sid, "panic")),
            );
            crate::types::rearm_device_replies();
        }
        let echo_active = sessions
            .values()
            .any(|s| s.lp.echo_pending_until.is_some_and(|t| t.elapsed().as_millis() < 50));
        crate::timer_res::set_high(crate::types::has_frame_receivers());
        let timeout_ms: u64 = if echo_active || data_ready {
            1
        } else if last_client_activity.elapsed().as_secs() < 2 {
            5
        } else if crate::types::has_frame_receivers() {
            16
        } else {
            50
        };
        // copied from run_server (4681f566, #428): a paste waiting for a
        // busy clipboard is finished once the read is done or overdue, and
        // what was held behind it is released, ahead of anything new.
        let (paste_waiting, mut pending) =
            release_held_behind_paste(&mut sessions, &groups, &mut ids, &mut bufs, &ns, &mut ended);
        let timeout_ms = if paste_waiting { timeout_ms.min(5) } else { timeout_ms };
        let first = if pending.is_empty() {
            msg_rx.recv_timeout(Duration::from_millis(timeout_ms)).ok()
        } else {
            msg_rx.try_recv().ok()
        };
        if let Some(m) = first {
            pending.push(m);
            while let Ok(m) = msg_rx.try_recv() {
                pending.push(m);
            }
        }
        // Keys and commands before frames, as run_server orders them.
        pending.sort_by_key(|m| match m {
            Msg::Req(_, CtrlReq::DumpState(..)) => 1,
            _ => 0,
        });
        for m in pending {
            run_other_session_lines(&mut sessions, &groups, &mut ended, &mut ids, &mut bufs, &ns);
            match m {
                Msg::Wake => crate::types::clear_wake_pending(),
                Msg::Req(sid, req) => {
                    if ended.iter().any(|(e, _)| *e == sid) {
                        continue;
                    }
                    if sid == HELD_SID {
                        held_last_request = Instant::now();
                    }
                    // Behind a paste still waiting for the clipboard, input
                    // and commands queue up in order; frames are still served
                    // (run_server, #428).
                    if let Some(s) = sessions.get_mut(&sid) {
                        if s.app.clipboard_paste_pending.is_some() && crate::server::holds_behind_paste(&req) {
                            s.lp.held_behind_paste.push(req);
                            continue;
                        }
                    }
                    if !matches!(req, CtrlReq::PtyWake | CtrlReq::DumpState(..)) {
                        last_client_activity = Instant::now();
                    }
                    if matches!(req, CtrlReq::PtyWake) {
                        crate::types::clear_wake_pending();
                    }
                    // #798 step 3: switch-client to a window or pane of a
                    // sibling session selects it there first, in process.
                    // A source job's command comes wrapped with its file
                    // (CtrlReq::InFile); `dispatch` unwraps it, and the
                    // switch above has to see the command inside.
                    // A hook's command sent over TCP runs with hooks off
                    // (CtrlReq::NoHooks, tmux CMDQ_STATE_NOHOOKS) for the
                    // rest of this request, as in run_server.
                    let (req, _no_hooks) = match req {
                        CtrlReq::NoHooks(inner) => (*inner, Some(crate::commands::NoHooksScope::enter())),
                        other => (other, None),
                    };
                    let (in_file, req) = match req {
                        CtrlReq::InFile(file, inner) => (Some(file), *inner),
                        other => (None, other),
                    };
                    let req = match switch_across(&mut sessions, &groups, sid, req, &mut ids, &mut bufs, &ns, &*pty_system, &mut ended) {
                        Some(req) => req,
                        None => continue,
                    };
                    // #798 round 26: detach-client -a reaches every client of
                    // the server, and -t a client of any session.
                    let req = match detach_across(&mut sessions, &groups, sid, req, &mut ids, &mut bufs, &ns, &*pty_system, &mut ended) {
                        Some(req) => req,
                        None => continue,
                    };
                    // #798 stage 2 (round 23): a move whose -s and -t name two
                    // sessions of this server moves the window or pane between
                    // their AppStates, in process (`across`).
                    let req = match across::move_across(&mut sessions, &groups, sid, req, &mut ids, &mut bufs, &ns, &*pty_system, &mut ended) {
                        Some(req) => req,
                        None => continue,
                    };
                    let req = match in_file {
                        Some(file) => CtrlReq::InFile(file, Box::new(req)),
                        None => req,
                    };
                    // What a grouped member's request changes, the other
                    // members show too; a frame pull or a wake changes nothing.
                    let propagate = !req.is_read_only_query()
                        && !matches!(
                            req,
                            CtrlReq::DumpState(..) | CtrlReq::PtyWake | CtrlReq::ClientActivity(_)
                        );
                    let Some(flow) = run_in(&mut sessions, &groups, sid, &mut ids, &mut bufs, &ns, propagate, |app, lp| {
                        super::dispatch::dispatch(app, lp, req, &*pty_system)
                    }) else { continue };
                    match flow {
                        Flow::Continue => {}
                        Flow::EndSession => ended.push((sid, "kill-session")),
                        Flow::KillServer { scoped_all } => {
                            shutdown(&mut sessions, &marker_path, pid, &ns, scoped_all)
                        }
                    }
                }
                Msg::Control(cmd, resp) => {
                    let is_new_session = matches!(cmd, ControlCmd::NewSession(_));
                    let outcome = match cmd {
                        ControlCmd::Ping => Outcome::Done(String::new()),
                        ControlCmd::Hold => {
                            hold_pin = Some(Instant::now() + HOLD_PIN);
                            let has_real = sessions.keys().any(|k| *k != HELD_SID);
                            if has_real || sessions.contains_key(&HELD_SID) {
                                Outcome::Done(String::new())
                            } else {
                                match create_held_session_guarded(&mut ids, &mut bufs, &ns, &msg_tx, &*pty_system, &globals) {
                                    Ok(s) => {
                                        sessions.insert(HELD_SID, s);
                                        Outcome::Done(String::new())
                                    }
                                    Err(msg) => Outcome::Failed(msg),
                                }
                            }
                        }
                        ControlCmd::Release => {
                            hold_pin = None;
                            // The marker as the list left exit-empty, before
                            // the CLI that ran the list returns.
                            if let Some(h) = sessions.get(&HELD_SID) {
                                let holds = !h.app.exit_empty;
                                if holds != held_marked {
                                    crate::session::set_held_marker(&h.app.port_file_base(), holds);
                                    held_marked = holds;
                                }
                            }
                            Outcome::Done(String::new())
                        }
                        ControlCmd::PaneSession(id) => Outcome::Done(sessions_holding_pane(&sessions, &groups, id).join("
")),
                        ControlCmd::NewSession(args) => {
                            match create_session_guarded(&args, &mut ids, &mut bufs, &ns, &msg_tx, &*pty_system, &globals) {
                                Ok(s) => {
                                    let sid = s.app.session_id;
                                    let text = new_session_output_guarded(&s.app, &args);
                                    sessions.insert(sid, s);
                                    had_session = true;
                                    Outcome::Done(text)
                                }
                                Err(msg) => {
                                    if sessions.is_empty() {
                                        failed_start_at = Some(Instant::now());
                                    }
                                    Outcome::Failed(msg)
                                }
                            }
                        }
                        ControlCmd::NewGroupedSession(args, target) => {
                            match create_grouped_session(
                                &mut sessions, &mut groups, &args, &target, &mut ids, &mut bufs, &ns, &msg_tx, &*pty_system, &globals,
                            ) {
                                Ok(text) => {
                                    had_session = true;
                                    Outcome::Done(text)
                                }
                                Err(msg) => Outcome::Failed(msg),
                            }
                        }
                    };
                    // The server's first new-session failed (a default-shell
                    // that does not start, #370): nothing holds the server, so
                    // it ends, as a tmux server whose first session fails and
                    // a per session server do. The next new-session starts a
                    // fresh server that reads its client's config, instead of
                    // joining this one and its config for up to 30 seconds.
                    let first_start_failed =
                        is_new_session && matches!(outcome, Outcome::Failed(_)) && !had_session && sessions.is_empty();
                    let _ = resp.send(outcome);
                    if first_start_failed {
                        wait_for_control_replies(Duration::from_secs(2));
                        shutdown(&mut sessions, &marker_path, pid, &ns, None);
                    }
                }
            }
        }
        run_other_session_lines(&mut sessions, &groups, &mut ended, &mut ids, &mut bufs, &ns);
        // Per session upkeep: alerts, reaping exited panes, the registry
        // self heal, frames for attached clients.
        let sids: Vec<usize> = sessions.keys().copied().collect();
        for sid in sids {
            // The held empty server has no pane to reap and no client: its
            // end is decided below, from exit-empty.
            if sid == HELD_SID || ended.iter().any(|(e, _)| *e == sid) {
                continue;
            }
            let flow = run_in(&mut sessions, &groups, sid, &mut ids, &mut bufs, &ns, false, |app, lp| {
                upkeep(app, lp, &*pty_system)
            });
            if flow == Some(Flow::EndSession) {
                ended.push((sid, "exit-empty"));
            }
        }
        // %output for the control clients, every pass (as run_server's
        // flush_pane_output), each pane drained once for all sessions.
        flush_control_output(&mut sessions, &groups);
        run_other_session_lines(&mut sessions, &groups, &mut ended, &mut ids, &mut bufs, &ns);
        if run_hook_starts(
            &mut sessions,
            &mut groups,
            &mut ids,
            &mut bufs,
            &ns,
            &msg_tx,
            &*pty_system,
            &globals,
        ) {
            had_session = true;
        }
        run_other_session_lines(&mut sessions, &groups, &mut ended, &mut ids, &mut bufs, &ns);
        // A grouped member that ends leaves its group, and the windows go to
        // a member that stays. When the group's windows ran out, every
        // member ends (tmux server_destroy_session_group).
        let ended = end_group_members(&mut sessions, &mut groups, ended);
        for (sid, _why) in ended {
            if let Some(s) = sessions.remove(&sid) {
                if let Ok(mut p) = globals.peers.write() {
                    p.retain(|p| p.sid != sid);
                }
                if sid == HELD_SID {
                    held_marked = false;
                } else {
                    last_exit_empty = s.app.exit_empty;
                }
                end_session_guarded(s, sessions.is_empty(), pid);
            }
        }
        notify_unlinked_windows(&sessions, &groups, &mut seen_windows);
        // #798 step 3 (#897 D): the held empty server. tmux's server_loop
        // keeps a server with no session while exit-empty is off, and runs a
        // client's whole command list first (`start-server ; set -g
        // exit-empty off`).
        let has_real = sessions.keys().any(|k| *k != HELD_SID);
        if has_real {
            // A session exists: the namespace's server is found through it.
            // The held one stops answering untargeted commands now (`.held`
            // goes) and ends once a line sent to it has run out.
            if held_marked {
                if let Some(h) = sessions.get(&HELD_SID) {
                    crate::session::set_held_marker(&h.app.port_file_base(), false);
                }
                held_marked = false;
            }
            held_ending_since = None;
            if !sessions.contains_key(&HELD_SID) {
                held_superseded_since = None;
            } else {
                let since = *held_superseded_since.get_or_insert_with(Instant::now);
                if held_last_request.elapsed() >= HELD_LINGER && since.elapsed() >= HELD_LINGER {
                    held_superseded_since = None;
                    if let Some(s) = sessions.remove(&HELD_SID) {
                        if let Ok(mut p) = globals.peers.write() {
                            p.retain(|p| p.sid != HELD_SID);
                        }
                        end_session_guarded(s, false, pid);
                    }
                }
            }
        } else if let Some(h) = sessions.get(&HELD_SID) {
            let holds = !h.app.exit_empty;
            if holds != held_marked {
                crate::session::set_held_marker(&h.app.port_file_base(), holds);
                held_marked = holds;
            }
            let pinned = hold_pin.is_some_and(|t| Instant::now() < t);
            if holds || pinned {
                held_ending_since = None;
            } else if held_ending_since.get_or_insert_with(Instant::now).elapsed() >= HELD_END_GRACE {
                shutdown(&mut sessions, &marker_path, pid, &ns, None);
            }
        } else if had_session && !last_exit_empty {
            // The last session ended with exit-empty off: the server stays,
            // empty, as tmux's does.
            match create_held_session_guarded(&mut ids, &mut bufs, &ns, &msg_tx, &*pty_system, &globals) {
                Ok(mut s) => {
                    // exit-empty is a server option: what the last session
                    // had is the server's, whatever the replay says.
                    s.app.exit_empty = false;
                    crate::session::set_held_marker(&s.app.port_file_base(), true);
                    held_marked = true;
                    sessions.insert(HELD_SID, s);
                }
                Err(_) => shutdown(&mut sessions, &marker_path, pid, &ns, None),
            }
        }
        if sessions.is_empty() {
            // tmux exit-empty: the last session ended. A server nobody gave
            // a session to (start-server) waits a little for one.
            // A failed start exits once its reply had a moment to be
            // written (the connection thread writes it).
            let failed_start = failed_start_at.map_or(false, |t| t.elapsed() >= Duration::from_millis(150));
            if had_session || failed_start || started.elapsed() > Duration::from_secs(30) {
                shutdown(&mut sessions, &marker_path, pid, &ns, None);
            }
        }
    }
}

/// Poll every session's paste that waits for a busy clipboard (run_server's
/// loop, #428): one whose read is done or overdue is delivered, and the
/// requests held behind it come back, in order, to run before anything new.
/// Returns whether a paste is still waiting, and the released requests.
fn release_held_behind_paste(
    sessions: &mut BTreeMap<usize, Session>,
    groups: &Groups,
    ids: &mut ServerIds,
    bufs: &mut ServerBuffers,
    ns: &Option<String>,
    ended: &mut Vec<(usize, &'static str)>,
) -> (bool, Vec<Msg>) {
    let mut waiting = false;
    let mut released = Vec::new();
    let sids: Vec<usize> = sessions
        .iter()
        .filter(|(_, s)| s.app.clipboard_paste_pending.is_some() || !s.lp.held_behind_paste.is_empty())
        .map(|(k, _)| *k)
        .collect();
    for sid in sids {
        if sessions.get(&sid).is_some_and(|s| s.app.clipboard_paste_pending.is_some()) {
            let flow = run_in(sessions, groups, sid, ids, bufs, ns, true, |app, lp| {
                if crate::commands::poll_pending_clipboard_paste(app) {
                    lp.state_dirty = true;
                }
                Ok(Flow::Continue)
            });
            if flow == Some(Flow::EndSession) {
                ended.push((sid, "panic"));
                continue;
            }
        }
        let Some(s) = sessions.get_mut(&sid) else { continue };
        if s.app.clipboard_paste_pending.is_some() {
            waiting = true;
        } else {
            released.extend(std::mem::take(&mut s.lp.held_behind_paste).into_iter().map(|r| Msg::Req(sid, r)));
        }
    }
    (waiting, released)
}

/// Run `f` for one session with the session entered (see the module comment),
/// a panic caught and reported, and the server wide counters taken back.
fn run_request<F>(s: &mut Session, ids: &mut ServerIds, bufs: &mut ServerBuffers, ns: &Option<String>, f: F) -> Flow
where
    F: FnOnce(&mut AppState, &mut SessionLoop) -> io::Result<Flow>,
{
    // `enter` is inside the guard too (#894): a panic there must end this
    // session, not unwind the loop thread and with it every session.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        bufs.lend(&mut s.app);
        enter(s, ids, ns);
        f(&mut s.app, &mut s.lp)
    }));
    // What the session set of cursor-style / cursor-blink stays its own.
    super::cursor_env::leave(&mut s.lp.cursor_env);
    ids.take_back(s.app.next_win_id, s.app.next_pane_id);
    // Even after a panic: the buffers belong to the server, not the session.
    bufs.take_back(&mut s.app);
    if std::mem::take(&mut s.lp.renamed) {
        follow_rename(s, ns);
    }
    match result {
        Ok(Ok(flow)) => flow,
        Ok(Err(e)) => {
            if crate::debug_log::server_log_enabled() {
                crate::debug_log::server_log("shared", &format!("request failed: {e}"));
            }
            Flow::Continue
        }
        // Quarantine: the panic hook logged it to crash.log; this session's
        // state may be half updated, so it ends, and only it.
        Err(_) => Flow::EndSession,
    }
}

/// `switch-client -t RAW` arriving for session `sid` whose target is a window
/// or pane of ANOTHER session of this server (#798 step 3, item 1). tmux
/// selects the window and pane in the destination session and moves the
/// client there (cmd-switch-client.c:140-151). The per session route checks
/// and pre-selects it on the destination's own listener, which here is served
/// by this loop, so it would wait on itself; the copied arm refuses it. Here
/// the loop does it in process: the target is resolved in the destination
/// with no side effect, then selected there by the destination's own copied
/// arm (as a target of its own session, so its hooks fire there), and then
/// the request goes on to `sid` with the session alone, which switches the
/// client exactly as a session target always has. A target that does not
/// resolve is the error on `sid`, nothing changes in the destination.
/// Returns the request to dispatch on `sid`, or None when it was answered.
#[allow(clippy::too_many_arguments)]
fn switch_across(
    sessions: &mut BTreeMap<usize, Session>,
    groups: &Groups,
    sid: usize,
    req: CtrlReq,
    ids: &mut ServerIds,
    bufs: &mut ServerBuffers,
    ns: &Option<String>,
    pty_system: &dyn portable_pty::PtySystem,
    ended: &mut Vec<(usize, &'static str)>,
) -> Option<CtrlReq> {
    let CtrlReq::SwitchClientTarget(raw, resp) = req else { return Some(req) };
    let dest = {
        let refs: Vec<route::SessionRef<'_>> = sessions
            .iter()
            .map(|(k, s)| route::SessionRef { sid: *k, name: &s.app.session_name, base: "" })
            .collect();
        // A grouped member's windows are in its group's holder.
        let holds = |k: usize, kind: route::IdKind, id: usize| {
            sessions.get(&groups.holder_of(k)).is_some_and(|s| match kind {
                route::IdKind::Pane => crate::tree::find_pane_by_id_global(&s.app, id).is_some(),
                route::IdKind::Window => s.app.windows.iter().any(|w| w.id == id),
            })
        };
        route::switch_client_destination(&raw, sid, &refs, holds)
    };
    let Some(dest) = dest else { return Some(CtrlReq::SwitchClientTarget(raw, resp)) };
    let local = route::within_session(&raw);
    let pt = crate::cli::parse_target(&local);
    let held = lend(sessions, groups, dest);
    let check = sessions.get(&dest).map(|d| {
        temp_target::resolve_temp_target(
            &d.app,
            &crate::types::TempTarget {
                win: pt.window,
                win_is_id: pt.window_is_id,
                win_name: pt.window_name.clone(),
                pane: pt.pane,
                pane_is_id: pt.pane_is_id,
                ..Default::default()
            },
        )
    });
    unlend(sessions, dest, held);
    let fail = |sessions: &mut BTreeMap<usize, Session>, msg: String| {
        if let Some(s) = sessions.get_mut(&sid) {
            s.app.status_message = Some((crate::server::helpers::status_line_error(&msg), Instant::now(), None));
            s.lp.state_dirty = true;
        }
        let _ = resp.send(format!("ERROR {}", msg));
    };
    match check {
        Some(Ok(_)) => {}
        Some(Err(msg)) => {
            fail(sessions, msg);
            return None;
        }
        None => return Some(CtrlReq::SwitchClientTarget(raw, resp)),
    }
    let (rtx, rrx) = mpsc::channel::<String>();
    let name = {
        let flow = run_in(sessions, groups, dest, ids, bufs, ns, true, |app, lp| {
            super::dispatch::dispatch(app, lp, CtrlReq::SwitchClientTarget(local, rtx), pty_system)
        })?;
        if flow == Flow::EndSession {
            ended.push((dest, "panic"));
        }
        sessions.get(&dest)?.app.session_name.clone()
    };
    match rrx.try_recv() {
        Ok(r) if r == "OK" => Some(CtrlReq::SwitchClientTarget(name, resp)),
        Ok(r) => {
            fail(sessions, r.trim_start_matches("ERROR ").to_string());
            None
        }
        Err(_) => {
            fail(sessions, format!("can't find session: {}", name));
            None
        }
    }
}

/// shared (#798 round 26): the detach requests whose clients are not all in
/// the session the request arrived for. tmux has one client list per server
/// (cmd-detach-client.c): `-a` detaches every client of the server but the
/// one it keeps, whatever session they are on, and `-t` names a client of any
/// session. The per session arms (dispatch.rs) see only their own session's
/// clients, so here `-a` first runs on every OTHER session keeping nobody but
/// the `-t` client (a sender's id is only ever in its own session), and a `-t`
/// client this session does not hold is detached by the session that does.
/// Returns the request to dispatch on `sid`, or None when it was answered.
#[allow(clippy::too_many_arguments)]
fn detach_across(
    sessions: &mut BTreeMap<usize, Session>,
    groups: &Groups,
    sid: usize,
    req: CtrlReq,
    ids: &mut ServerIds,
    bufs: &mut ServerBuffers,
    ns: &Option<String>,
    pty_system: &dyn portable_pty::PtySystem,
    ended: &mut Vec<(usize, &'static str)>,
) -> Option<CtrlReq> {
    let others: Vec<usize> = sessions
        .keys()
        .copied()
        .filter(|k| *k != sid && !ended.iter().any(|(e, _)| e == k))
        .collect();
    match req {
        CtrlReq::DetachAllOtherClients(except_cid, keep, kill_parent) => {
            for k in others {
                let r = CtrlReq::DetachAllOtherClients(except_cid, keep.clone(), kill_parent);
                let flow = run_in(sessions, groups, k, ids, bufs, ns, false, |app, lp| {
                    super::dispatch::dispatch(app, lp, r, pty_system)
                });
                if flow == Some(Flow::EndSession) {
                    ended.push((k, "destroy-unattached"));
                }
            }
            Some(CtrlReq::DetachAllOtherClients(except_cid, keep, kill_parent))
        }
        CtrlReq::ForceDetachClientByTty(tty, kill_parent) => {
            let here = sessions
                .get(&sid)
                .is_some_and(|s| crate::server::resolve_detach_target(&s.app, &tty).is_some());
            let holder = if here {
                None
            } else {
                others
                    .into_iter()
                    .find(|k| sessions.get(k).is_some_and(|s| crate::server::resolve_detach_target(&s.app, &tty).is_some()))
            };
            let Some(k) = holder else { return Some(CtrlReq::ForceDetachClientByTty(tty, kill_parent)) };
            let flow = run_in(sessions, groups, k, ids, bufs, ns, false, |app, lp| {
                super::dispatch::dispatch(app, lp, CtrlReq::ForceDetachClientByTty(tty, kill_parent), pty_system)
            });
            if flow == Some(Flow::EndSession) {
                ended.push((k, "destroy-unattached"));
            }
            None
        }
        other => Some(other),
    }
}

/// shared (#798 round 22): after a rename-session moved the session's
/// registry files, move what the loop holds for it onto the new name too, as
/// run_server's arm does for its own: the single name guard (#505), and the
/// session's peer entry, by which the other sessions' lines, the connection
/// threads (`CONNECTION_SESSION`) and its jobs (`job_identity`) know it.
fn follow_rename(s: &mut Session, ns: &Option<String>) {
    let base = s.app.port_file_base();
    s._guard = None;
    s._guard = crate::platform::acquire_session_mutex(&base);
    let Some(globals) = LOOP_GLOBALS.with(|g| g.borrow().clone()) else { return };
    let Ok(mut peers) = globals.peers.write() else { return };
    if let Some(p) = peers.iter_mut().find(|p| p.sid == s.app.session_id) {
        p.name = s.app.session_name.clone();
        p.base = base.clone();
        p.identity = Arc::new(job_identity(s.app.control_port.unwrap_or(0), ns, &base));
    }
}

/// The identity a new connection of session `sid` runs its jobs with: its
/// peer entry's, which follows a rename (#798 round 22); `fallback` (the one
/// it was made with) before the entry exists.
fn current_identity(globals: &Globals, sid: usize, fallback: &Arc<Vec<(String, String)>>) -> Arc<Vec<(String, String)>> {
    globals
        .peers
        .read()
        .ok()
        .and_then(|peers| peers.iter().find(|p| p.sid == sid).map(|p| p.identity.clone()))
        .unwrap_or_else(|| fallback.clone())
}

/// Why a command line arriving for session `sid` is not run, if it is not:
/// a command the shared server does not run (`router`). A move naming another
/// session of the server is served since round 23 (`across`).
/// The default mode's refusal (connection.rs new-session arm,
/// `reserved_session_name_error`) of the first `new-session -s NAME` in
/// `line` whose name this server's namespace cannot keep (discussion #844).
fn reserved_new_session_name(line: &str) -> Option<String> {
    let ns = crate::server::server_namespace();
    for part in crate::config::split_chained_commands_pub(line.trim()) {
        let words = crate::commands::parse_command_line(&part);
        if !matches!(words.first().map(String::as_str), Some("new-session" | "new")) {
            continue;
        }
        let mut i = 1;
        while i < words.len() {
            let name = if words[i] == "-s" {
                i += 1;
                words.get(i).cloned()
            } else {
                words[i].strip_prefix("-s").filter(|v| !v.is_empty()).map(str::to_string)
            };
            if let Some(msg) = name.and_then(|n| crate::session::reserved_session_name_error(ns.as_deref(), &n)) {
                return Some(msg);
            }
            i += 1;
        }
    }
    None
}

fn refused_line(_globals: &Globals, _sid: usize, line: &str, aliases: &Aliases) -> Option<String> {
    router::first_unsupported_aliased(line, |name| alias_of(aliases, name))
}

/// Point the process wide state a request may read or a pane child may
/// inherit at session `s`.
fn enter(s: &mut Session, ids: &ServerIds, ns: &Option<String>) {
    ids.lend(&mut s.app.next_win_id, &mut s.app.next_pane_id);
    let base = s.app.port_file_base();
    if let Ok(mut g) = CURRENT.lock() {
        g.clear();
        g.push_str(&base);
    }
    std::env::set_var("PSMUX_TARGET_SESSION", &base);
    crate::commands::publish_job_env(s.app.control_port, ns.as_deref());
    if let Some(ref d) = s.cwd {
        let _ = std::env::set_current_dir(d);
    }
    // Not set_shared_host_colors: entering a session changes no pane's light
    // or dark (each session's own pass looks with its own colours,
    // pane_theme::send_updates), and its wake made every pass start the next.
    crate::types::point_shared_host_colors(s.app.host_colors.clone());
    super::cursor_env::enter(&s.lp.cursor_env);
}

/// One session's upkeep for one loop pass (copied from the tail of
/// run_server's loop iteration, server/mod.rs at 0145958f).
fn upkeep(app: &mut AppState, lp: &mut SessionLoop, pty_system: &dyn portable_pty::PtySystem) -> io::Result<Flow> {
    helpers::drain_host_events(app);
    crate::format::set_sessionless(false);
    // copied from run_server (cc32087b): a set-option a hook or a key binding
    // ran in process already wrote its value; this is the rest of what the
    // SetOption request does.
    for option in std::mem::take(&mut app.in_process_option_writes) {
        let sync = crate::warm_pane_sync::for_option_change(&option, app);
        crate::warm_pane_sync::apply(app, pty_system, sync);
        if option == "pane-border-status" || option == "pane-border-type" {
            resize_all_panes(app);
        }
        if option == "window-size" && crate::resize_window::refresh_dynamic_window_sizes(app) {
            resize_all_panes(app);
        }
        lp.meta_dirty = true;
        lp.state_dirty = true;
    }
    // copied from run_server (4681f566): tmux's click timer (DoubleClick1Pane
    // after the double click window) and the built-in multi click finish.
    // Without it a double or triple click selected but never copied, and a
    // DoubleClick1Pane binding never ran.
    if (app.click_state.is_some() || app.click_finish_at.is_some())
        && crate::window_ops::click_timer_tick(app)
    {
        lp.state_dirty = true;
        lp.meta_dirty = true;
    }
    if lp.last_alert_check.elapsed() >= Duration::from_secs(1) {
        lp.last_alert_check = Instant::now();
        let alerts = helpers::check_window_activity(app);
        if alerts.flags_changed {
            lp.meta_dirty = true;
        }
        for event in &alerts.hooks {
            crate::commands::fire_hooks(app, event);
        }
    }
    // A name check skipped by the throttle is owed now (#1162).
    if helpers::window_name_check_pending(app) && super::frame::auto_rename_windows(app) {
        lp.meta_dirty = true;
        lp.state_dirty = true;
    }
    if lp.last_registry_check.elapsed() >= Duration::from_secs(5) {
        lp.last_registry_check = Instant::now();
        ensure_session_registry_files(app);
    }
    // copied from run_server (4681f566): the results of an in process
    // run-shell (a hook's, a key binding's), which nothing drained here, so a
    // `-b` job's failure never reached the status line and a foreground
    // job's output never opened its popup.
    if let Some(rx) = app.run_shell_rx.as_ref() {
        let mut results = Vec::new();
        while let Ok(item) = rx.try_recv() {
            results.push(item);
        }
        for (title, text) in results {
            if title == crate::run_shell::STATUS_TITLE {
                app.status_message = Some((text, Instant::now(), None));
                lp.state_dirty = true;
            } else if !text.is_empty() {
                let lines: Vec<&str> = text.lines().collect();
                let width = lines.iter().map(|l| l.len()).max().unwrap_or(40).max(20) as u16 + 4;
                let height = (lines.len() as u16 + 2).max(5);
                crate::copy_mode::park_pane_mode(app);
                app.mode = Mode::PopupMode {
                    look: crate::popup::PopupLook::titled(&title),
                    command: title,
                    output: text,
                    process: None,
                    width: width.min(120),
                    height,
                    close: Default::default(),
                    popup_pane: None,
                    scroll_offset: 0,
                };
                lp.state_dirty = true;
            }
        }
    }
    if let Some(rx) = app.format_job_rx.as_ref() {
        let mut fresh = Vec::new();
        while let Ok(item) = rx.try_recv() {
            fresh.push(item);
        }
        for (cmd, output) in fresh {
            if let Ok(mut guard) = app.format_shell_cache.lock() {
                guard.insert(cmd, crate::types::ShellEntry { at: Instant::now(), value: output, running: false });
            }
            lp.state_dirty = true;
        }
    }
    // copied from run_server (server/mod.rs at 6048ad78, the top of its loop):
    // pipe-pane's input pumps and finished sinks (round 22).
    service_pipe_panes(app);
    // copied from run_server (server/mod.rs line 9736 at 6048ad78): a popup
    // whose command exited closes as -E/-EE/-K say, and the command lines
    // waiting on it (display-popup from a CLI) return (round 22).
    if !app.popup_waiters.is_empty() {
        crate::popup::note_popup_exit(app);
    }
    if let Mode::PopupMode { ref mut popup_pane, close, .. } = app.mode {
        let should_close = match popup_pane {
            Some(ref mut pane) => matches!(pane.child.try_wait(), Ok(Some(status)) if close.closes_on_exit(status.exit_code())),
            None => false,
        };
        if should_close {
            crate::copy_mode::close_overlay(app);
            lp.state_dirty = true;
        }
    }
    crate::popup::settle_popup_waiters(app);
    session_timers(app, lp);
    // Reap exited floating panes (copied).
    for win in app.windows.iter_mut() {
        if win.floating.is_empty() { continue; }
        let before = win.floating.len();
        win.floating.retain_mut(|fp| !matches!(fp.pane.child.try_wait(), Ok(Some(_))));
        if win.floating.len() != before {
            win.floating_focus = if win.floating.is_empty() { None } else { Some(win.floating.len() - 1) };
            lp.state_dirty = true;
        }
    }
    if lp.last_reap.elapsed() >= Duration::from_millis(100) {
        lp.last_reap = Instant::now();
        crate::server::helpers::drain_osc52(app);
        // #450 `@heal-crashed-panes`, before the reap prunes the pane.
        if heal_crashed_panes(app, pty_system) {
            lp.state_dirty = true;
        }
        let (all_empty, any_pruned, any_newly_dead) = tree::reap_children(app)?;
        if any_pruned {
            resize_all_panes(app);
        }
        if any_pruned || any_newly_dead {
            lp.state_dirty = true;
            lp.meta_dirty = true;
            crate::commands::fire_hooks(app, "pane-died");
            crate::commands::fire_hooks(app, "pane-exited");
        }
        control::sync_window_changes(app);
        if app.exit_empty && all_empty {
            return Ok(Flow::EndSession);
        }
    }
    // copied from run_server (server/mod.rs at 4681f566, "Subscription
    // check"), r27: a -CC client's refresh-client -B subscriptions are
    // expanded at most once a second each and %subscription-changed sent
    // when a value changed, as in the default mode.
    if !app.control_clients.is_empty() {
        let now_sub = Instant::now();
        let mut to_check: Vec<(u64, String, String, String)> = Vec::new();
        for client in app.control_clients.values_mut() {
            if client.subscriptions.is_empty() {
                continue;
            }
            let sub_names: Vec<String> = client.subscriptions.keys().cloned().collect();
            for name in sub_names {
                if let Some(last) = client.subscription_last_check.get(&name) {
                    if now_sub.duration_since(*last).as_secs() < 1 {
                        continue;
                    }
                }
                client.subscription_last_check.insert(name.clone(), now_sub);
                let (target, format) = client.subscriptions[&name].clone();
                to_check.push((client.client_id, name, target, format));
            }
        }
        let mut sub_notifs: Vec<(u64, crate::types::ControlNotification)> = Vec::new();
        for (cid, name, target, format) in &to_check {
            let Some(mut last) = app.control_clients.get_mut(cid)
                .map(|cc| std::mem::take(&mut cc.subscription_values)) else { continue };
            let notifs = check_subscription(app, &mut last, name, target, format);
            if let Some(cc) = app.control_clients.get_mut(cid) {
                cc.subscription_values = last;
            }
            sub_notifs.extend(notifs.into_iter().map(|n| (*cid, n)));
        }
        for (cid, notif) in sub_notifs {
            if let Some(cc) = app.control_clients.get(&cid) {
                let _ = cc.notification_tx.send(notif);
            }
        }
    }
    // The push (copied, sent to this session's clients only).
    if (!lp.clients.is_empty() || !lp.viewers.is_empty())
        && (lp.state_dirty || lp.meta_dirty)
        && lp.last_push.elapsed() >= Duration::from_millis(4)
    {
        super::frame::push(app, lp)?;
    }
    Ok(Flow::Continue)
}

/// copied from run_server (server/mod.rs, the #450 block before its reap):
/// with the opt in `@heal-crashed-panes`, a pane whose shell exited within
/// 4 s of its spawn is respawned in place, once per pane, instead of being
/// pruned. True when a pane was respawned.
fn heal_crashed_panes(app: &mut AppState, pty_system: &dyn portable_pty::PtySystem) -> bool {
    if !app.heal_crashed_panes() {
        return false;
    }
    let grace = Duration::from_millis(4000);
    let mut to_heal: Vec<(usize, Vec<usize>, usize)> = Vec::new();
    for wi in 0..app.windows.len() {
        for id in tree::collect_pane_ids(&app.windows[wi].root) {
            if app.healed_pane_ids.contains(&id) { continue; }
            let Some(path) = tree::find_path_by_id(&app.windows[wi].root, id) else { continue; };
            if let Some(pane) = tree::active_pane_mut(&mut app.windows[wi].root, &path) {
                let young = pane.spawned_at.map(|t| t.elapsed() < grace).unwrap_or(false);
                if !young { continue; }
                if matches!(pane.child.try_wait(), Ok(Some(_))) {
                    to_heal.push((wi, path, id));
                }
            }
        }
    }
    let mut healed = false;
    for (wi, path, id) in to_heal {
        match crate::window_ops::heal_respawn_pane(app, pty_system, wi, &path) {
            Ok(()) => {
                app.healed_pane_ids.insert(id);
                healed = true;
                crate::debug_log::server_log("heal", &format!(
                    "respawned crashed pane {} in window {} (@heal-crashed-panes)", id, wi));
            }
            Err(e) => crate::debug_log::server_log("heal", &format!(
                "heal respawn failed for pane {}: {}", id, e)),
        }
    }
    healed
}

/// The timed parts of run_server's loop that no request drives.
fn session_timers(app: &mut AppState, lp: &mut SessionLoop) {
    // copied from run_server (server/mod.rs, the status-interval timer after
    // the push): the status-interval hooks, and a frame with the status
    // formats expanded again, so a strftime clock keeps ticking.
    if app.should_run_status_interval_timer()
        && app.last_status_interval_fire.elapsed().as_secs() >= app.status_interval
    {
        app.last_status_interval_fire = Instant::now();
        let cmds: Vec<String> = app.hooks.get("status-interval").cloned().unwrap_or_default();
        let cmds: Vec<String> = cmds.iter().map(|c| crate::commands::ensure_background(c)).collect();
        crate::commands::run_hook_commands(app, &cmds);
        lp.state_dirty = true;
    }
    // copied from run_server (the PaneChooser timeout): display-panes closes
    // after display-panes-time.
    if let Mode::PaneChooser { opened_at } = &app.mode {
        if opened_at.elapsed() > Duration::from_millis(app.display_panes_time_ms) {
            crate::copy_mode::close_overlay(app);
            lp.state_dirty = true;
        }
    }
}

/// The data-ready work at the top of run_server's loop (copied): mouse
/// protocol attribution and the CPR and colour query answers, for one session.
fn data_ready_work(app: &mut AppState, cpr: bool, color: bool) {
    for win in &mut app.windows {
        crate::tree::for_each_pane_mut(&mut win.root, &mut |pane| {
            crate::window_ops::update_mouse_proto_owner(pane);
        });
        for fp in win.floating.iter_mut() {
            crate::window_ops::update_mouse_proto_owner(&mut fp.pane);
        }
    }
    if cpr {
        for win in &mut app.windows {
            helpers::drain_cpr_pending(&mut win.root);
        }
        if let Mode::PopupMode { popup_pane: Some(ref mut pane), .. } = app.mode {
            if pane.cpr_pending.swap(false, Ordering::AcqRel) {
                let (r, c) = pane.term.lock().map(|g| g.screen().cursor_position()).unwrap_or((0, 0));
                let response = format!("\x1b[{};{}R", r + 1, c + 1);
                let _ = pane.writer.write_all(response.as_bytes());
                let _ = pane.writer.flush();
            }
        }
        if let Some(win) = app.windows.get_mut(app.active_idx) {
            for fp in win.floating.iter_mut() {
                if fp.pane.cpr_pending.swap(false, Ordering::AcqRel) {
                    let (r, c) = fp.pane.term.lock().map(|g| g.screen().cursor_position()).unwrap_or((0, 0));
                    let response = format!("\x1b[{};{}R", r + 1, c + 1);
                    let _ = fp.pane.writer.write_all(response.as_bytes());
                    let _ = fp.pane.writer.flush();
                }
            }
        }
    }
    if color {
        let colors = app.host_colors.clone().unwrap_or_else(crate::types::HostColors::campbell);
        for win in &mut app.windows {
            helpers::drain_color_queries(&mut win.root, &colors);
            for fp in win.floating.iter_mut() {
                let bits = fp.pane.color_query_pending.swap(0, Ordering::AcqRel);
                if bits != 0 {
                    let own = crate::types::pane_palette(fp.pane.id);
                    helpers::answer_color_queries_for_pane(bits, &mut *fp.pane.writer, fp.pane.child_pid, &colors, own);
                }
            }
        }
        if let Mode::PopupMode { popup_pane: Some(ref mut pane), .. } = app.mode {
            let bits = pane.color_query_pending.swap(0, Ordering::AcqRel);
            if bits != 0 {
                let own = crate::types::pane_palette(pane.id);
                helpers::answer_color_queries_for_pane(bits, &mut *pane.writer, pane.child_pid, &colors, own);
            }
        }
    }
}

/// The device reply drain of run_server's loop (copied), for one session.
fn device_reply_work(app: &mut AppState) {
    for win in &mut app.windows {
        helpers::drain_device_replies(&mut win.root);
        for fp in win.floating.iter_mut() {
            if let Some(b) = crate::types::take_device_replies(fp.pane.id) {
                let _ = fp.pane.writer.write_all(&b);
                let _ = fp.pane.writer.flush();
            }
        }
    }
    if let Mode::PopupMode { popup_pane: Some(ref mut pane), .. } = app.mode {
        if let Some(b) = crate::types::take_device_replies(pane.id) {
            let _ = pane.writer.write_all(&b);
            let _ = pane.writer.flush();
        }
    }
}

/// The reply to the CLI's new-session: the session's name (the CLI attaches
/// to it), then what `-P` prints (tmux: `#{session_name}:` by default).
fn new_session_output(app: &AppState, args: &NewSessionArgs) -> String {
    let mut out = format!("session={}", app.session_name);
    if args.print {
        let fmt = args.format.as_deref().unwrap_or("#{session_name}:");
        out.push('\n');
        out.push_str(&expand_format(fmt, app));
    }
    out
}

fn session_alive_elsewhere(base: &str) -> bool {
    let Ok(port) = std::fs::read_to_string(crate::paths::port_file(base)) else { return false };
    let Ok(port) = port.trim().parse::<u16>() else { return false };
    let Ok(addr) = format!("127.0.0.1:{}", port).parse::<std::net::SocketAddr>() else { return false };
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

const MAX_NEW_SESSION_CELLS: u64 = 1 << 22;

fn new_session_size_error(args: &NewSessionArgs) -> Option<String> {
    let (width, height) = match (args.width, args.height) {
        (None, None) => return None,
        (width, height) => (width.unwrap_or(80), height.unwrap_or(24)),
    };
    let width = if width > 1 { width } else { 120 };
    let height = if height > 1 { height } else { 30 };
    let cells = u64::from(width) * u64::from(height);
    if cells > MAX_NEW_SESSION_CELLS {
        return Some(format!(
            "size too large: {}x{} is {} cells, more than {}",
            width, height, cells, MAX_NEW_SESSION_CELLS
        ));
    }
    None
}

/// Create a session in this server (run_server's start up, copied and cut
/// down to what step 2 serves).
fn create_session(
    args: &NewSessionArgs,
    ids: &mut ServerIds,
    bufs: &mut ServerBuffers,
    ns: &Option<String>,
    msg_tx: &mpsc::Sender<Msg>,
    pty_system: &dyn portable_pty::PtySystem,
    globals: &Arc<Globals>,
) -> Result<Session, String> {
    create_session_opts(args, &GroupStart::default(), ids, bufs, ns, msg_tx, pty_system, globals)
}

/// How a session that joins a group starts (#798 stage 3).
#[derive(Default)]
struct GroupStart {
    /// The prefix of the name tmux gives it without `-s`: `<prefix>-<id>`.
    name_prefix: Option<String>,
    /// False when it joins a group that has windows: it gets the group's
    /// windows instead of a first window of its own, and its
    /// session-created hook fires once it holds them.
    no_first_window: bool,
    /// The held empty server (#798 step 3): named `__warm__`, id `HELD_SID`.
    held: bool,
}

#[allow(clippy::too_many_arguments)]
fn create_session_opts(
    args: &NewSessionArgs,
    group: &GroupStart,
    ids: &mut ServerIds,
    bufs: &mut ServerBuffers,
    ns: &Option<String>,
    msg_tx: &mpsc::Sender<Msg>,
    pty_system: &dyn portable_pty::PtySystem,
    globals: &Arc<Globals>,
) -> Result<Session, String> {
    if let Some(msg) = new_session_size_error(args) {
        return Err(msg);
    }
    let mut preset_id = None;
    let name = match args.name.as_deref().filter(|n| !n.is_empty()) {
        // The held empty server: the standby's name, which the CLI routes an
        // untargeted command to while it is held, and hides from `ls`.
        _ if group.held => {
            preset_id = Some(HELD_SID);
            "__warm__".to_string()
        }
        Some(n) => n.to_string(),
        None => match group.name_prefix.as_deref() {
            Some(prefix) => {
                let id = crate::session::allocate_session_id();
                preset_id = Some(id);
                groups::grouped_session_name(prefix, id)
            }
            None => crate::session::next_session_name(ns.as_deref()),
        },
    };
    // The same names the per session path refuses: one that collides with an
    // -L namespace's registry, and one no registry file name can carry.
    if !group.held {
        if let Some(msg) = crate::session::reserved_session_name_error(ns.as_deref(), &name) {
            return Err(msg);
        }
    }
    let base = match ns {
        Some(n) => format!("{}__{}", n, name),
        None => name.clone(),
    };
    if session_alive_elsewhere(&base) {
        return Err(format!("duplicate session: {}", name));
    }
    let guard = match crate::platform::acquire_session_mutex(&base) {
        Some(g) => Some(g),
        None => return Err(format!("duplicate session: {}", name)),
    };
    let cwd = args
        .start_dir
        .as_deref()
        .or(args.cwd.as_deref())
        // A missing -c directory starts the session in home (#1152).
        .and_then(crate::util::session_start_dir);

    let mut app = AppState::new(name.clone());
    app.warm_pane.surge_max = crate::types::machine_surge_max();
    app.warm_pane.boot_cap = crate::types::machine_boot_cap();
    // r27 (#608): the session's `priority` is the class the server runs at,
    // as run_server sets it before its config (server/mod.rs "Claim a
    // scheduling class"): PSMUX_PRIORITY in the server's environment, else
    // the default. The config below may set it again. It used to stay at the
    // default whatever the environment chose, so show-options misreported it.
    app.priority = crate::platform::resolve_priority(None, false);
    if app.host_colors.is_none() {
        if let Ok(spec) = std::fs::read_to_string(crate::paths::host_colors_file()) {
            let hc = crate::types::HostColors::from_spec(spec.trim());
            if hc.has_any() || hc.dark.is_some() {
                app.host_colors = Some(hc);
            }
        }
    }
    {
        let (fjtx, fjrx) = mpsc::channel();
        app.format_job_tx = Some(fjtx);
        app.format_job_rx = Some(fjrx);
    }
    app.socket_name = ns.clone();
    app.session_id = preset_id.unwrap_or_else(crate::session::allocate_session_id);
    app.attached_clients = 0;
    let sid = app.session_id;

    let (tx, rx) = mpsc::channel::<CtrlReq>();    app.control_tx = Some(tx.clone());
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    app.control_port = Some(port);
    let session_key = random_key();
    app.session_key = session_key.clone();
    // The connection threads read the alias table the session writes.
    let aliases: Aliases = app.command_aliases.clone();
    let stop = Arc::new(AtomicBool::new(false));

    // From here on the session holds things a failure must give back (its
    // registry files, its listener, its panes, the lent ids), so everything
    // that can fail or panic runs under one guard (#894): a panic, in the
    // user's config, a hook or the first window, becomes an ordinary failure
    // of this new-session and goes through the cleanup below, and the other
    // sessions and the server keep running.
    // The config and the session-created hooks may make or read buffers.
    bufs.lend(&mut app);
    // The new session's cursor options: the server's, then its config's and
    // the replayed `set -g` writes (`cursor_env`).
    let cursor_saved = super::cursor_env::begin_new_session();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        set_up_session(&mut app, args, ids, ns, msg_tx, pty_system, globals, &base, cwd.as_deref(), (tx, rx), listener, &aliases, &stop, !group.no_first_window)
    }))
    .unwrap_or_else(|_| Err("create session failed: internal error (see crash.log)".to_string()));
    let cursor_env = super::cursor_env::adopt(&cursor_saved);
    ids.take_back(app.next_win_id, app.next_pane_id);
    bufs.take_back(&mut app);
    let mark = match result {
        Ok(mark) => mark,
        Err(msg) => {
            stop.store(true, Ordering::Release);
            let _ = std::net::TcpStream::connect(("127.0.0.1", port));
            crate::session::remove_session_registry_files(std::path::Path::new(&crate::paths::port_file(&base)));
            let windows = &mut app.windows;
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tree::kill_all_children_batch(windows)));
            return Err(msg);
        }
    };
    if let Some(tx) = app.control_tx.clone() {
        let peer = Peer {
            sid,
            name: name.clone(),
            key: session_key,
            base: base.clone(),
            tx,
            aliases: aliases.clone(),
            identity: Arc::new(job_identity(app.control_port.unwrap_or(0), ns, &base)),
        };
        join_peers(globals, peer, mark);
    }
    let mut lp = SessionLoop::new(aliases);
    lp.cursor_env = cursor_env;
    Ok(Session { app, lp, cwd, port, stop, _guard: guard })
}

/// TEST-ONLY, compiled out of release builds: hold the server up for the
/// milliseconds in `var`, as run_server does at the same points
/// (tests/test_new_session_{hang,readiness,no_orphan}.ps1).
#[cfg(debug_assertions)]
fn startup_fault_delay(var: &str) {
    if let Some(ms) = std::env::var(var).ok().and_then(|v| v.parse::<u64>().ok()) {
        thread::sleep(Duration::from_millis(ms));
    }
}

/// The part of `create_session` that runs with the new session holding its
/// listener and files: entering it, its registry files, its threads, the
/// config, the first window and the hooks. Runs under `create_session`'s
/// guard; an `Err` or a panic here is cleaned up there.
#[allow(clippy::too_many_arguments)]
fn set_up_session(
    app: &mut AppState,
    args: &NewSessionArgs,
    ids: &mut ServerIds,
    ns: &Option<String>,
    msg_tx: &mpsc::Sender<Msg>,
    pty_system: &dyn portable_pty::PtySystem,
    globals: &Arc<Globals>,
    base: &str,
    cwd: Option<&std::path::Path>,
    channel: (mpsc::Sender<CtrlReq>, mpsc::Receiver<CtrlReq>),
    listener: TcpListener,
    aliases: &Aliases,
    stop: &Arc<AtomicBool>,
    first_window: bool,
) -> Result<usize, String> {
    let sid = app.session_id;
    let session_key = app.session_key.clone();
    let (tx, rx) = channel;

    // Enter the new session before anything can spawn a child or allocate
    // an id (load_config may run run-shell, create_window spawns the shell).
    ids.lend(&mut app.next_win_id, &mut app.next_pane_id);
    std::env::set_var("PSMUX_TARGET_SESSION", base);
    crate::commands::publish_job_env(app.control_port, ns.as_deref());
    if let Some(d) = cwd {
        let _ = std::env::set_current_dir(d);
    }
    if let Ok(mut g) = CURRENT.lock() {
        g.clear();
        g.push_str(base);
    }

    // .key before .port (issue #496), then the per session files.
    let _ = std::fs::write(crate::paths::key_file(base), session_key.as_bytes());
    ensure_session_registry_files(app);

    // Requests of this session, tagged and handed to the loop.
    {
        let fwd = msg_tx.clone();
        thread::spawn(move || {
            for req in rx {
                if fwd.send(Msg::Req(sid, req)).is_err() {
                    break;
                }
            }
        });
    }
    let identity: Arc<Vec<(String, String)>> =
        Arc::new(job_identity(app.control_port.unwrap_or(0), ns, base));
    {
        let stop = stop.clone();
        let key = session_key.clone();
        let aliases = aliases.clone();
        let globals = globals.clone();
        thread::spawn(move || {
            for conn in listener.incoming() {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = conn else { continue };
                clear_inherit_socket(&stream);
                let tx = tx.clone();
                let key = key.clone();
                let aliases = aliases.clone();
                let globals = globals.clone();
                let identity = current_identity(&globals, sid, &identity);
                thread::spawn(move || {
                    serve_session_connection(stream, tx, &key, aliases, sid, &globals, &identity)
                });
            }
        });
    }

    crate::util::merge_session_env_into_app(app, &args.env);
    crate::config::populate_default_bindings(app);
    // The first session of the server keeps the config's commands for a
    // source job (tmux runs the config once, at server start).
    let runs_startup_config = startup_config_pending();
    app.startup_numbering = runs_startup_config;
    load_config(app);
    if runs_startup_config {
        // The record a user can look at, as the per session server writes
        // it after its config load (#370); the client is told over the port.
        write_config_warnings_log(&app.config_warnings);
    } else {
        // tmux runs the config, and so its plugins, once per server: the
        // first session started them. Left queued here, a later source-file
        // in this session would start them again.
        app.pending_plugin_scripts.clear();
    }
    // The server wide writes made so far (set -g, setenv -g, set-hook -g,
    // bind): tmux keeps them once per server, so a new session has them
    // before its first window and its hooks (#798 round 26, `apply_replayed`).
    // The ones made from here until it is a peer are queued for it then
    // (`join_peers`, from `mark`).
    {
        let patterns = app.update_environment.values();
        crate::environ::seed_session_from_start_env(&mut app.environment, &mut app.env_scopes, &patterns);
    }
    let (replayed, mark) = replay_snapshot(globals);
    apply_replayed(app, &replayed);
    // tmux sizes a new session from the global table, so a `set -g
    // default-size` made earlier counts now. Then the size, as the per
    // session server takes it (cmd-new-session.c:249-280).
    if let Some(value) = replayed_global_default_size(&replayed) {
        app.default_size = value;
    }
    crate::resize_window::size_new_session(app, args.width, args.height);
    // r27: `conpty-host` (crate::conpty_host), a server option read at
    // server start: run_server applies it once its config ran, before the
    // first window. The shared server never did, so `auto` and a directory
    // were ignored and #{conpty_host_reason} said "conpty-host is inbox".
    // Here the first session's config decides it, once per server.
    {
        static CONPTY_HOST_APPLIED: std::sync::Once = std::sync::Once::new();
        CONPTY_HOST_APPLIED.call_once(|| {
            let _ = crate::conpty_host::apply(&crate::conpty_host::setting_of(app));
        });
    }
    // No spare panes in step 2 (the refill channel is never set).
    app.warm_pane.target = 0;
    resize_all_panes(app);
    if !first_window {
        // A member joining a group with windows: they are lent to it.
        return Ok(mark);
    }
    #[cfg(debug_assertions)]
    startup_fault_delay("PSMUX_TEST_WINDOW_DELAY_MS");
    let created = if let Some(ref raw) = args.raw {
        create_window_raw(pty_system, app, raw)
    } else {
        create_window(pty_system, app, args.command.as_deref(), args.start_dir.as_deref(), false)
    };
    if let Err(e) = created {
        // As the per session server does when its first window fails (#370):
        // the report the CLI points the user at, under this session's base.
        #[cfg(windows)]
        crate::server::write_startup_error_log(&e, base);
        return Err(format!("create window failed: {e}"));
    }
    resize_all_panes(app);
    apply_initial_window_name(app, args.window_name.as_deref());
    crate::commands::fire_hooks(app, "client-attached");
    crate::commands::fire_hooks(app, "session-created");
    if runs_startup_config {
        start_startup_config_job(app);
        // The plugin scripts the config declared, as the per session server
        // starts them once its window exists; the loop answers their psmux
        // calls once this session is in it.
        drop(spawn_plugin_scripts(app));
    }
    Ok(mark)
}

/// `create_session` with the rest of it guarded too (#894): a panic before
/// the session holds anything (its name, its state, its listener) is a failed
/// new-session, never the end of the server.
fn create_session_guarded(
    args: &NewSessionArgs,
    ids: &mut ServerIds,
    bufs: &mut ServerBuffers,
    ns: &Option<String>,
    msg_tx: &mpsc::Sender<Msg>,
    pty_system: &dyn portable_pty::PtySystem,
    globals: &Arc<Globals>,
) -> Result<Session, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        create_session(args, ids, bufs, ns, msg_tx, pty_system, globals)
    }))
    .unwrap_or_else(|_| Err("create session failed: internal error (see crash.log)".to_string()))
}

/// Make the held empty server (#798 step 3): a session with no window,
/// guarded as `create_session_guarded`.
fn create_held_session_guarded(
    ids: &mut ServerIds,
    bufs: &mut ServerBuffers,
    ns: &Option<String>,
    msg_tx: &mpsc::Sender<Msg>,
    pty_system: &dyn portable_pty::PtySystem,
    globals: &Arc<Globals>,
) -> Result<Session, String> {
    let start = GroupStart { name_prefix: None, no_first_window: true, held: true };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        create_session_opts(&NewSessionArgs::default(), &start, ids, bufs, ns, msg_tx, pty_system, globals)
    }))
    .unwrap_or_else(|_| Err("create session failed: internal error (see crash.log)".to_string()))
}

#[allow(clippy::too_many_arguments)]
fn run_hook_starts(
    sessions: &mut BTreeMap<usize, Session>,
    groups: &mut Groups,
    ids: &mut ServerIds,
    bufs: &mut ServerBuffers,
    ns: &Option<String>,
    msg_tx: &mpsc::Sender<Msg>,
    pty_system: &dyn portable_pty::PtySystem,
    globals: &Arc<Globals>,
) -> bool {
    let starts = HOOK_STARTS.with(|q| std::mem::take(&mut *q.borrow_mut()));
    let mut made = false;
    for (hook_sid, args, group, no_hooks) in starts {
        let _scope = no_hooks.then(crate::commands::NoHooksScope::enter);
        made |= run_hook_start(
            sessions, groups, hook_sid, args, group, ids, bufs, ns, msg_tx, pty_system, globals,
        );
    }
    made
}

#[allow(clippy::too_many_arguments)]
fn run_hook_start(
    sessions: &mut BTreeMap<usize, Session>,
    groups: &mut Groups,
    hook_sid: usize,
    mut args: NewSessionArgs,
    group: Option<String>,
    ids: &mut ServerIds,
    bufs: &mut ServerBuffers,
    ns: &Option<String>,
    msg_tx: &mpsc::Sender<Msg>,
    pty_system: &dyn portable_pty::PtySystem,
    globals: &Arc<Globals>,
) -> bool {
    let Some(hook_cwd) = sessions.get(&hook_sid).map(|s| s.cwd.clone()) else {
        log_hook_start(&format!(
            "new-session from a hook dropped: session {hook_sid} is gone"
        ));
        return false;
    };
    if let Some(target) = group {
        // `new-session -t` (#798): made as the CLI's grouped start makes it.
        let result = prepare_hook_start(&mut args, hook_cwd.as_deref()).and_then(|()| {
            create_grouped_session(sessions, groups, &args, &target, ids, bufs, ns, msg_tx, pty_system, globals)
        });
        let msg = match result {
            // The server wide writes reached it as it was made
            // (pply_replayed, join_peers).
            Ok(_) => return true,
            Err(msg) => msg,
        };
        log_hook_start(&format!("new-session -t from a hook failed: {msg}"));
        if let Some(s) = sessions.get_mut(&hook_sid) {
            s.app.status_message = Some((msg, Instant::now(), None));
            s.lp.state_dirty = true;
        }
        return false;
    }
    let result = prepare_hook_start(&mut args, hook_cwd.as_deref())
        .and_then(|()| create_session_guarded(&args, ids, bufs, ns, msg_tx, pty_system, globals));
    let msg = match result {
        Ok(s) => {
            let sid = s.app.session_id;
            sessions.insert(sid, s);
            return true;
        }
        Err(msg) => msg,
    };
    log_hook_start(&format!("new-session from a hook failed: {msg}"));
    if let Some(s) = sessions.get_mut(&hook_sid) {
        s.app.status_message = Some((msg, Instant::now(), None));
        s.lp.state_dirty = true;
    }
    false
}

fn log_hook_start(text: &str) {
    if crate::debug_log::server_log_enabled() {
        crate::debug_log::server_log("shared", text);
    }
}

/// `new_session_output` guarded (#894): the `-P -F` expansion of a session
/// that was made. A panic in it loses only the printed text; the reply still
/// names the session, so the CLI attaches to it.
fn new_session_output_guarded(app: &AppState, args: &NewSessionArgs) -> String {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| new_session_output(app, args)))
        .unwrap_or_else(|_| format!("session={}", app.session_name))
}

/// Run `f` for every session, each under its own guard (#894): the loop's
/// own per session work outside a request (the data ready and device reply
/// passes). The session a panic happens in is named in the crash report and
/// returned, to be ended; the others go on. Returns the sessions to end.
#[cfg_attr(not(test), allow(dead_code))]
fn for_each_session_guarded<F>(sessions: &mut BTreeMap<usize, Session>, f: F) -> Vec<usize>
where
    F: FnMut(&mut AppState, &mut SessionLoop),
{
    for_each_holder_guarded(sessions, &Groups::new(), f)
}

/// `for_each_session_guarded` over the sessions that hold windows: a grouped
/// member that does not hold its group's windows has no pane of its own, and
/// its group's panes are served once, by the holder.
fn for_each_holder_guarded<F>(sessions: &mut BTreeMap<usize, Session>, groups: &Groups, mut f: F) -> Vec<usize>
where
    F: FnMut(&mut AppState, &mut SessionLoop),
{
    let mut panicked = Vec::new();
    for (sid, s) in sessions.iter_mut() {
        if groups.is_borrower(*sid) {
            continue;
        }
        let app = &mut s.app;
        let lp = &mut s.lp;
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Ok(mut g) = CURRENT.lock() {
                g.clear();
                g.push_str(&app.port_file_base());
            }
            // A pane's DECRQSS answer reads cursor-style (#1081).
            super::cursor_env::enter(&lp.cursor_env);
            f(app, lp)
        }));
        super::cursor_env::leave(&mut lp.cursor_env);
        if caught.is_err() {
            panicked.push(*sid);
        }
    }
    panicked
}

/// `end_session` guarded (#894): it runs for a session that may have just
/// panicked half way through a change, so its own panic must not take the
/// loop, and the other sessions, with it.
fn end_session_guarded(s: Session, last: bool, pid: u32) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || end_session(s, last, pid, None)));
}

/// `end_session_guarded` for the server's own end (kill-server): a control
/// client hears `%exit server exited`, as run_server's shutdown says it
/// (server/mod.rs, #825), not the bare `%exit` of a session that ended.
fn end_session_server_exit_guarded(s: Session, pid: u32) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || end_session(s, false, pid, Some("server exited"))));
}

/// End one session: its registry files first (so nothing new reaches it),
/// its clients detached, its panes killed, its listener closed.
fn end_session(mut s: Session, last: bool, pid: u32, exit_reason: Option<&str>) {
    if last {
        // The orphan reaper must never see this process claimed by the data
        // dir with no `.port` naming it (run_server's shutdown order, #686).
        let _ = std::fs::remove_file(crate::paths::server_marker_file(pid));
    }
    let base = s.app.port_file_base();
    crate::session::remove_session_registry_files(std::path::Path::new(&crate::paths::port_file(&base)));
    for cid in s.lp.clients.iter() {
        crate::types::send_directive_to_client(*cid, "DETACH");
    }
    // Control clients of the session: `%exit`, as run_server's exit-empty
    // and kill-server paths send it, then a moment for the writers to flush.
    if !s.app.control_clients.is_empty() {
        control::emit_notification(&s.app, crate::types::ControlNotification::Exit { reason: exit_reason.map(str::to_string) });
        std::thread::sleep(Duration::from_millis(80));
        s.app.control_clients.clear();
    }
    tree::kill_all_children_batch(&mut s.app.windows);
    s.stop.store(true, Ordering::Release);
    let _ = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], s.port)),
        Duration::from_millis(200),
    );
    if !s.lp.clients.is_empty() {
        std::thread::sleep(Duration::from_millis(50));
        for cid in s.lp.clients.iter() {
            crate::types::teardown_client_connection(*cid);
        }
    }
}

/// End the server: every session, the namespace marker, then the process.
fn shutdown(
    sessions: &mut BTreeMap<usize, Session>,
    marker_path: &std::path::Path,
    pid: u32,
    ns: &Option<String>,
    scoped_all: Option<bool>,
) -> ! {
    let _ = std::fs::remove_file(crate::paths::server_marker_file(pid));
    registry::remove_marker_if_ours(marker_path, pid);
    let all: Vec<usize> = sessions.keys().copied().collect();
    for sid in all {
        if let Some(s) = sessions.remove(&sid) {
            end_session_server_exit_guarded(s, pid);
        }
    }
    if let Some(all) = scoped_all {
        // An attached client's kill-server ends every server on its socket
        // (#649), as run_server's KillServerScoped does. This server's files
        // are gone already, so the sweep only reaches the others.
        let scope = if all {
            crate::session::KillScope::All
        } else {
            crate::session::KillScope::Namespace(ns.as_deref())
        };
        crate::session::kill_servers_in_scope(std::path::Path::new(&crate::paths::psmux_dir()), scope, None);
    }
    crate::types::shutdown_persistent_streams();
    std::thread::sleep(Duration::from_millis(10));
    std::process::exit(0);
}

/// Peek at a session connection's opening; refuse what the shared server
/// does not run, hand everything else to the per session protocol handler.
fn serve_session_connection(
    stream: std::net::TcpStream,
    tx: mpsc::Sender<CtrlReq>,
    key: &str,
    aliases: Aliases,
    sid: usize,
    globals: &Arc<Globals>,
    identity: &Arc<Vec<(String, String)>>,
) {
    // A job this connection's handler starts (run-shell, an if-shell
    // condition) runs as this session. The process wide job environment
    // names whichever session the loop entered last, which is not this one
    // whenever the loop is not running this session's request.
    crate::commands::set_connection_job_env(Some(identity.clone()));
    let own_name = globals
        .peers
        .read()
        .ok()
        .and_then(|peers| peers.iter().find(|p| p.sid == sid).map(|p| p.name.clone()));
    CONNECTION_SESSION.with(|c| *c.borrow_mut() = own_name);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(2000)));
    let mut buf = vec![0u8; 16 * 1024];
    let deadline = Instant::now() + Duration::from_millis(2000);
    let mut n = 0usize;
    // Whether this connection's `OK` went out from here (#798 step 2b).
    let mut pre_acked = false;
    PRE_ACKED.with(|c| c.set(false));
    loop {
        match stream.peek(&mut buf) {
            Ok(0) => return,
            Ok(got) => {
                n = got;
                if router::opening_complete(&buf[..n]) || n == buf.len() {
                    break;
                }
                // A CLI run-shell waits for the handler's acknowledgement of
                // its capability before it sends a line: decide now. The
                // gated arm below serves it, every command line checked.
                if router::opening_negotiates_run_shell(&buf[..n], key) {
                    break;
                }
            }
            Err(_) => break,
        }
        // A whole good AUTH line and nothing after it: a client that waits
        // for `OK` before its next line (an attach, client.rs
        // establish_connection, or a script's raw TCP one shot). Answer it
        // here at once, as the handler would, and decide from the line that
        // follows (#798 step 2b). A timed wait (AUTH_ALONE_GRACE, 30 ms)
        // used to tell such a client from a one shot CLI whose command was
        // still on its way, which cost every OK waiting connection 30 ms and
        // sent a one shot that waits for OK to the handler unchecked. The
        // handler and `refuse` skip their own `OK` (take_pre_acked). A CLI
        // that writes its command right after AUTH reads the same bytes.
        if !pre_acked
            && router::opening_authenticates(&buf[..n], key)
            && buf[..n].iter().filter(|b| **b == b'\n').count() == 1
            && buf[n - 1] == b'\n'
        {
            let mut w = &stream;
            if w.write_all(b"OK\n").and_then(|_| w.flush()).is_err() {
                return;
            }
            pre_acked = true;
            PRE_ACKED.with(|c| c.set(true));
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    // Still nothing after the `OK` at the deadline: as an attach was before.
    // Bytes after it that make no whole line yet (a first line over the peek
    // buffer, one still arriving) stay on the gated arm below, as before the
    // `OK` moved here: the handler must not take them unchecked.
    let waits_for_ok = pre_acked && n > 0 && buf[..n].iter().filter(|b| **b == b'\n').count() == 1 && buf[n - 1] == b'\n';
    let opening = router::parse_opening(&buf[..n]);
    match opening {
        router::Opening::Command {
            key: opening_key,
            line,
            lines,
        } if opening_key == key && line == "job-environ" => {
            refuse(stream, &Outcome::Done(job_environ_reply(identity)), lines)
        }
        router::Opening::Command { key: k, line, lines } if k == key => {
            // #798 step 3: a line whose target names ANOTHER session of this
            // server (a hook's or the server's own line sent to this
            // listener, or any client) runs on that session's handler, as if
            // it had been sent to that session's listener. The client
            // authenticated for this server already; every session of it is
            // the same user's, as every session of a tmux socket is.
            let (tx, aliases, sid, identity) = match sibling_peer(globals, sid, &line) {
                Some(p) => (p.tx, p.aliases, p.sid, p.identity),
                None => (tx, aliases, sid, identity.clone()),
            };
            match refused_line(globals, sid, &line, &aliases) {
                // r27 (discussion #844): a new-session this listener does not
                // serve still refuses a name the namespace's registry cannot
                // keep with the default mode's message, not as unknown.
                Some(name) => match reserved_new_session_name(&line) {
                    Some(msg) => refuse(stream, &Outcome::Failed(msg), lines),
                    None => refuse(stream, &Outcome::Unsupported(name), lines),
                },
                // #798 step 3: the held empty server has no session; a
                // command that needs one fails as on tmux's empty server.
                None if sid == HELD_SID && router::first_needing_session_aliased(&line, |n| alias_of(&aliases, n)).is_some() => {
                    refuse(stream, &Outcome::Failed(NO_CURRENT_TARGET.into()), lines)
                }
                None => {
                    note_group_kill_line(globals, sid, &line);
                    apply_global_writes(&line, sid, globals);
                    serve_gated(stream, tx, key, aliases, sid, globals, lines, identity);
                }
            }
        }
        // A control mode client (-C/-CC, #798 stage 3): the per session
        // handler serves it with this session's channel, as a per session
        // server does; its requests (ControlRegister and the rest) have
        // copied arms in `dispatch`, and its %output comes from the loop's
        // `flush_control_output`. A command it sends that the shared server
        // does not run gets that command's error reply.
        // Nothing attaches to the held empty server: tmux's `attach` with no
        // session says `no sessions`.
        router::Opening::Control { key: k } if k == key && sid == HELD_SID => refuse(stream, &Outcome::Failed("no sessions".into()), 1),
        // A client that waits for `OK` before its first line: an attach,
        // or a one shot that reads the `OK` first (a script's raw TCP). On
        // the held server every line after AUTH is checked, so an attach's
        // lines are refused and a served command still runs.
        router::Opening::Undecided | router::Opening::Persistent { .. } if waits_for_ok && sid == HELD_SID => {
            serve_gated(stream, tx, key, aliases, sid, globals, 1, identity.clone());
        }
        router::Opening::Control { key: k } if k == key => connection::handle_connection(stream, tx, key, aliases),
        // A client waiting for `OK` (an attach): the handler answers it, as
        // before; its second line is `PERSISTENT`, and an attached client's
        // connection is not gated.
        // Its lines spread their server wide writes from inside the handler
        // (`spread_connection_line`).
        router::Opening::Undecided if waits_for_ok => {
            mark_connection_spreads(sid, globals);
            connection::handle_connection(stream, tx, key, aliases)
        }
        // A good AUTH, then bytes but no whole command line: a first line
        // over the peek buffer, or one still arriving at the deadline (#897
        // B). The handler answers it as a per session server does, but every
        // command line it gets is checked first.
        router::Opening::Undecided if router::opening_authenticates(&buf[..n], key) => {
            serve_gated(stream, tx, key, aliases, sid, globals, 1, identity.clone());
        }
        // An attached client, or no good AUTH (the handler refuses it).
        _ => {
            mark_connection_spreads(sid, globals);
            connection::handle_connection(stream, tx, key, aliases)
        }
    }
}

/// The session of this server a command line arriving on session `sid`'s
/// listener must run in instead (`route::sibling_for_line`), if any.
fn sibling_peer(globals: &Globals, sid: usize, line: &str) -> Option<Peer> {
    let peers = globals.peers.read().ok()?;
    let refs: Vec<route::SessionRef<'_>> = peers
        .iter()
        .map(|p| route::SessionRef { sid: p.sid, name: &p.name, base: &p.base })
        .collect();
    let dest = route::sibling_for_line(line, sid, &refs)?;
    peers.iter().find(|p| p.sid == dest).cloned()
}

fn capture_job_context() -> Option<crate::format::JobContext> {
    let env = crate::commands::job_environment();
    let dir = std::env::current_dir().ok();
    Some(Box::new(move |command: &mut std::process::Command| {
        command.env_clear();
        command.envs(env);
        if let Some(dir) = dir {
            command.current_dir(dir);
        }
    }))
}

fn job_identity(port: u16, ns: &Option<String>, base: &str) -> Vec<(String, String)> {
    let mut vars = crate::commands::job_env_vars(Some(port), ns.as_deref());
    vars.push(("PSMUX_TARGET_SESSION".to_string(), base.to_string()));
    vars
}

fn with_session_identity(
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    identity: &[(String, String)],
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let mut out: Vec<(std::ffi::OsString, std::ffi::OsString)> = env
        .into_iter()
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            !identity
                .iter()
                .any(|(owned, _)| owned.eq_ignore_ascii_case(&name))
        })
        .collect();
    out.extend(
        identity
            .iter()
            .map(|(name, value)| (name.into(), value.into())),
    );
    out
}

fn job_environ_reply(identity: &[(String, String)]) -> String {
    use base64::Engine;
    let env = with_session_identity(crate::commands::job_environment(), identity);
    base64::engine::general_purpose::STANDARD.encode(crate::client_env::encode_env_block(env))
}

/// The value of command alias `name` in a session's alias table.
fn alias_of(aliases: &Aliases, name: &str) -> Option<String> {
    crate::command_alias::read(aliases).get(name)
}

/// A connected loopback pair: (the end the protocol handler serves, the end
/// this server writes the client's lines into and reads the replies from).
fn loopback_pair() -> io::Result<(std::net::TcpStream, std::net::TcpStream)> {
    let l = TcpListener::bind(("127.0.0.1", 0))?;
    let ours = std::net::TcpStream::connect(l.local_addr()?)?;
    let (theirs, _) = l.accept()?;
    clear_inherit_socket(&ours);
    clear_inherit_socket(&theirs);
    let _ = ours.set_nodelay(true);
    let _ = theirs.set_nodelay(true);
    Ok((theirs, ours))
}

/// The gate's read tick: the first, and the longest it doubles to while the
/// client sends nothing. It only bounds how long a client that keeps its end
/// open after the reply holds the connection's threads.
const GATE_TICK_FIRST: Duration = Duration::from_millis(1000);
const GATE_TICK_MAX: Duration = Duration::from_secs(16);

/// Serve a one shot connection whose opening was admitted, checking EVERY
/// command line it sends, not only the first (#897 B).
///
/// The per session protocol handler reads further lines of a one shot
/// connection (a batch, the CLI's `session-info` barrier), and only the
/// opening can be peeked before it starts, so a refused command on a later
/// line, or on a first line that came too late or too long for the peek, ran
/// anyway. Here the handler gets its own loopback connection and this thread
/// forwards the client's lines into it one by one: the `checked` opening lines
/// as they are (the AUTH line, and the TARGET and command lines the router has
/// already checked), a TARGET line right after AUTH as it is, and every other
/// line only after the same check as the opening (aliases applied). A server
/// wide write on a later line is not propagated to the other sessions: the
/// handler may never run it (a one shot connection stops reading after some
/// commands, display-message -p among them), and propagating it anyway would
/// leave the sessions disagreeing. A refused line ends the request: nothing from it
/// on reaches the handler, and once the handler's replies so far have been
/// passed back, the client gets the per session unknown command reply for it.
/// Persistent (attached) connections never come here.
fn serve_gated(
    outer: std::net::TcpStream,
    tx: mpsc::Sender<CtrlReq>,
    key: &str,
    aliases: Aliases,
    sid: usize,
    globals: &Globals,
    checked: usize,
    identity: Arc<Vec<(String, String)>>,
) {
    use std::io::BufRead;
    // The `OK` this connection already got (#798 step 2b) is the handler's
    // to skip, on its own thread below, or `refuse`'s on this one.
    let acked = take_pre_acked();
    let keep_acked = || PRE_ACKED.with(|c| c.set(acked));
    let (inner, mut to_handler) = match loopback_pair() {
        Ok(p) => p,
        Err(e) => {
            // No way to check the rest: refuse rather than run it unchecked.
            keep_acked();
            refuse(outer, &Outcome::Failed(format!("server error: {e}")), checked);
            return;
        }
    };
    let (Ok(mut to_client), Ok(mut from_handler)) = (outer.try_clone(), to_handler.try_clone()) else {
        keep_acked();
        refuse(outer, &Outcome::Failed("server error".to_string()), checked);
        return;
    };
    // A clone is a new, inheritable socket handle (as connection.rs notes at
    // its clone sites): a job the handler starts (run-shell) inherited the
    // client's socket and held the connection open past a kill-server, so
    // the CLI waited for that job instead of seeing its reply lost.
    clear_inherit_socket(&to_client);
    clear_inherit_socket(&from_handler);
    {
        let key = key.to_string();
        let aliases = aliases.clone();
        thread::spawn(move || {
            crate::commands::set_connection_job_env(Some(identity));
            PRE_ACKED.with(|c| c.set(acked));
            connection::handle_connection(inner, tx, &key, aliases)
        });
    }
    let refusal: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let done = Arc::new(AtomicBool::new(false));
    let replies = {
        let refusal = refusal.clone();
        let done = done.clone();
        thread::spawn(move || {
            let _ = io::copy(&mut from_handler, &mut to_client);
            if let Some(text) = refusal.lock().ok().and_then(|mut r| r.take()) {
                let _ = to_client.write_all(text.as_bytes());
            }
            let _ = to_client.flush();
            let _ = to_client.shutdown(std::net::Shutdown::Write);
            done.store(true, Ordering::Release);
        })
    };
    // The timeout only lets this loop see `done` for a client that keeps its
    // end open after the reply's EOF; a CLI closes it, which ends the read at
    // once. A wait-for held open for a long time (#968) costs one wake per
    // tick on top of the handler's own one second client check, so the tick
    // doubles on each idle timeout up to GATE_TICK_MAX: 50 parked waits at a
    // fixed 1 s tick doubled the default mode's server CPU.
    let mut tick = GATE_TICK_FIRST;
    let _ = outer.set_read_timeout(Some(tick));
    let mut r = io::BufReader::new(outer);
    let mut pending: Vec<u8> = Vec::new();
    let mut index = 0usize;
    // The opening's command line was checked, and its server wide writes
    // propagated, by the caller when it is among the `checked` lines.
    let mut first_command_done = checked > 1;
    'read: loop {
        if done.load(Ordering::Acquire) {
            break;
        }
        let eof = match r.read_until(b'\n', &mut pending) {
            Ok(0) => true,
            Ok(_) if pending.ends_with(b"\n") => false,
            Ok(_) => continue, // the last line, without its newline: EOF next
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {
                if tick < GATE_TICK_MAX {
                    tick = (tick * 2).min(GATE_TICK_MAX);
                    let _ = r.get_ref().set_read_timeout(Some(tick));
                }
                continue;
            }
            Err(_) => break,
        };
        if !pending.is_empty() {
            let text = String::from_utf8_lossy(&pending).trim().to_string();
            // The header lines of a CLI run-shell (session.rs
            // send_run_shell_with_response): an optional TARGET, then
            // CLIENT_CWD, which the handler reads only after a negotiated
            // AUTH and which is not a command.
            let pass = index < checked
                || text.is_empty()
                || (index == 1 && text.starts_with("TARGET "))
                || ((index == 1 || index == 2) && text.starts_with("CLIENT_CWD "));
            if !pass {
                if let Some(name) = refused_line(globals, sid, &text, &aliases) {
                    if let Ok(mut slot) = refusal.lock() {
                        *slot = Some(reply::reply_text(&Outcome::Unsupported(name)));
                    }
                    break 'read;
                }
                if sid == HELD_SID && router::first_needing_session_aliased(&text, |n| alias_of(&aliases, n)).is_some() {
                    if let Ok(mut slot) = refusal.lock() {
                        *slot = Some(reply::reply_text(&Outcome::Failed(NO_CURRENT_TARGET.into())));
                    }
                    break 'read;
                }
                if !first_command_done {
                    // The opening's command, which the peek could not see.
                    apply_global_writes(&text, sid, globals);
                }
                first_command_done = true;
            }
            if to_handler.write_all(&pending).and_then(|_| to_handler.flush()).is_err() {
                break;
            }
            pending.clear();
            index += 1;
        }
        if eof {
            break;
        }
    }
    let _ = to_handler.shutdown(std::net::Shutdown::Write);
    let _ = replies.join();
}

/// A server wide write (`router::is_global_write`) arriving on one session's
/// listener is first tried on every OTHER session of the server, on its own
/// per session handler, and remembered for sessions created later; then the
/// connection goes on to run it on its own session as usual, so its reply is
/// the per session one. Runs on the connection thread, never on the loop, so
/// the loop is free to serve the deliveries. A delivery does not pass a
/// listener, so the delivery itself is neither routed nor propagated.
/// The deliveries go through the server's delivery thread, after any write
/// queued before (a hook's), and this waits for them as it always did.
fn apply_global_writes(line: &str, sid: usize, globals: &Globals) {
    let writes = router::global_writes(line);
    if writes.is_empty() {
        return;
    }
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let queued = record_and_queue(globals, sid, writes, Box::new(move || {
        let _ = done_tx.send(());
    }));
    if queued > 0 {
        let _ = done_rx.recv();
    }
}

/// Answer a refused connection: the `OK` of a good AUTH, then the reply.
fn refuse(stream: std::net::TcpStream, outcome: &Outcome, opening_lines: usize) {
    use std::io::BufRead;
    let mut w = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    clear_inherit_socket(&w);
    let mut r = io::BufReader::new(stream);
    let mut line = String::new();
    for _ in 0..opening_lines {
        line.clear();
        let _ = r.read_line(&mut line);
    }
    let mut out = if take_pre_acked() { String::new() } else { String::from("OK\n") };
    out.push_str(&reply::reply_text(outcome));
    let _ = w.write_all(out.as_bytes());
    let _ = w.flush();
    let _ = w.shutdown(std::net::Shutdown::Write);
    let _ = r.get_ref().set_read_timeout(Some(Duration::from_millis(10)));
    let mut sink = [0u8; 4096];
    while let Ok(k) = io::Read::read(&mut r, &mut sink) {
        if k == 0 {
            break;
        }
    }
}

/// shared (#798, source-file): server wide writes a sourced file applied in
/// session `own`'s state alone (`source::note_applied_line`). They join the
/// replay list for sessions made later at once, then a thread delivers them
/// to every other session of the server and runs `then`, so what the source
/// does next (its next command, its answer to the client) comes after every
/// session has them. Called on the loop thread, which the deliveries need
/// free, so it never waits here. The deliveries keep their order with every
/// other server wide write (the delivery thread); `then` runs on a thread of
/// its own once they are done, since a source job may make more writes.
/// `own` is the session's id (a rename keeps it).
pub(super) fn spread_writes_then(own: usize, writes: Vec<String>, then: impl FnOnce() + Send + 'static) {
    let after: Box<dyn FnOnce() + Send> = Box::new(move || {
        thread::spawn(then);
    });
    match LOOP_GLOBALS.with(|g| g.borrow().clone()) {
        Some(globals) if !writes.is_empty() => {
            record_and_queue(&globals, own, writes, after);
        }
        _ => after(),
    }
}

/// The global `default-size` the server wide writes so far leave: the value of
/// the last `set -g default-size`, the default after a `set -gu`, `None` when
/// no write names it.
fn replayed_global_default_size(writes: &[String]) -> Option<String> {
    let mut found = None;
    for write in writes {
        let words = crate::commands::parse_command_line(write);
        if !matches!(words.first().map(String::as_str), Some("set-option" | "set")) {
            continue;
        }
        let mut flags = String::new();
        let mut operands = words[1..].iter();
        let mut name = None;
        for word in operands.by_ref() {
            if word.starts_with('-') && word.len() > 1 && word != "--" {
                flags.push_str(&word[1..]);
            } else {
                if word != "--" {
                    name = Some(word.clone());
                }
                break;
            }
        }
        let name = name.or_else(|| operands.next().cloned());
        if name.as_deref() != Some("default-size") || !flags.contains('g') {
            continue;
        }
        found = Some(if flags.contains('u') {
            crate::resize_window::DEFAULT_SIZE_TEXT.to_string()
        } else {
            match operands.next() {
                Some(value) if crate::resize_window::default_size_pattern_matches(value) => value.clone(),
                _ => continue,
            }
        });
    }
    found
}

/// A command a hook runs in session `app` (`run_in_other_session` sees every
/// one): its server wide writes go to every other session and to sessions
/// made later (`spread_writes_then`). The delivered lines run as plain
/// requests (no hook depth), so they are not spread again.
/// The other sessions are found by id: inside a rename-session's own hooks
/// the peer list still has the old name.
pub(crate) fn spread_hook_writes(app: &AppState, cmd: &str) {
    let writes = router::global_writes(cmd);
    if writes.is_empty() {
        return;
    }
    let Some(globals) = LOOP_GLOBALS.with(|g| g.borrow().clone()) else { return };
    // #798 round 26: queued, not a thread per command, so the other sessions
    // get a hook's writes in the order it made them.
    record_and_queue(&globals, app.session_id, writes, Box::new(|| {}));
}

/// The server wide writes made so far, for a session being made, and the
/// mark `join_peers` takes the ones made after this from (#798 round 26).
fn replay_snapshot(globals: &Globals) -> (Vec<String>, usize) {
    match globals.replay.lock() {
        Ok(r) => (r.iter().map(|(_, w)| w.clone()).collect(), r.len()),
        Err(_) => (Vec::new(), 0),
    }
}

/// Apply the server wide writes made before this session existed to it, as
/// lines of its config (they are all config directives, `is_global_write`),
/// before its first window and its creation hooks, as tmux's new session
/// finds the server's one global table (#798 round 26: they were delivered
/// once the session was made, so a `set-hook -g session-created` set at run
/// time never fired for it, and its own hook's `set -ga` came back again).
/// A line that fails is not a config error of this session.
fn apply_replayed(app: &mut AppState, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let warnings = app.config_warnings.len();
    let warn_line = app.config_warn_line.take();
    for line in lines {
        crate::config::parse_config_line(app, &replayed_config_line(line));
    }
    app.config_warnings.truncate(warnings);
    app.config_warn_line = warn_line;
}

/// A recorded server wide write as a config line that means what the same
/// write means to a session's listener (`deliver`). The recorded form is the
/// wire form: every operand double quoted (`router::without_target`), and a
/// `-t TARGET` after the value still there (`set -g @k v -t B:`, a psmux
/// extension the listener's `parse_set_option_args` reads). The config parser
/// keeps the quotes of a set-hook name (`"session-created"` never fires) and
/// takes everything after a set-option name as its value (`v" "-t" "B:`), so
/// (r27) the words are parsed the way the listener parses them and requoted
/// only where needed. bind-key and unbind-key lines are kept as recorded.
fn replayed_config_line(line: &str) -> String {
    let words = crate::commands::parse_command_line(line);
    let Some((name, rest)) = words.split_first() else { return line.to_string() };
    let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
    let out: Vec<String> = match name.as_str() {
        "set-option" | "set" | "set-window-option" | "setw" => {
            let parsed = crate::cli::parse_set_option_args(&rest);
            let mut out = vec![name.clone()];
            let flags: String = parsed.flag_chars.chars().filter(|c| *c != 't').collect();
            if !flags.is_empty() {
                out.push(format!("-{flags}"));
            }
            if parsed.positionals.iter().any(|p| p.starts_with('-')) {
                out.push("--".to_string());
            }
            if let Some(option) = parsed.positionals.first() {
                out.push(option.to_string());
            }
            if parsed.positionals.len() > 1 {
                // The listener stores the operands after the name joined by
                // one space (connection.rs, set-option).
                out.push(parsed.positionals[1..].join(" "));
            }
            out
        }
        "set-hook" | "set-environment" | "setenv" => words.clone(),
        _ => return line.to_string(),
    };
    out.iter().map(|w| config_quote(w)).collect::<Vec<_>>().join(" ")
}

/// A word for a config line: bare when it holds only characters the config
/// parser reads literally, else single quoted (literal in a config, no
/// escapes, no `#` comment, no `$` expansion), else double quoted.
fn config_quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "@_-./:,=+%^!".contains(c));
    if plain {
        word.to_string()
    } else if !word.contains('\'') {
        format!("'{word}'")
    } else {
        crate::util::quote_arg(word)
    }
}

/// Make session `peer.sid` a peer: from now on writes are queued for it. The
/// writes made between its `replay_snapshot` (`mark`) and now by OTHER
/// sessions never reached it, so they are queued for it here, in order,
/// under the same lock every writer queues under; its own (its config's
/// hooks) it already holds.
fn join_peers(globals: &Globals, peer: Peer, mark: usize) {
    let Ok(r) = globals.replay.lock() else { return };
    let sid = peer.sid;
    let missed: Vec<String> = r
        .iter()
        .skip(mark)
        .filter(|(origin, _)| *origin != sid)
        .map(|(_, w)| w.clone())
        .collect();
    if let Ok(mut p) = globals.peers.write() {
        p.push(peer.clone());
    }
    if !missed.is_empty() {
        queue_deliveries(globals, vec![peer], missed, Box::new(|| {}));
    }
    drop(r);
}

/// The control listener protocol, spoken only by the shared CLI:
/// `AUTH <key>`, then `new-session` followed by `field=value` lines (values
/// escaped by `router::encode_field`) and `end`, or `ping`. The reply is
/// written by `reply::reply_text`.
/// Control replies the loop has answered (or will) that their connection
/// thread has not written yet. A server that ends right after an answer
/// (its first new-session failed) waits for them, so the CLI reads why.
static CONTROL_REPLIES_OWED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Counts a reply written (or given up) when its connection thread leaves.
struct OwedReply;

impl Drop for OwedReply {
    fn drop(&mut self) {
        CONTROL_REPLIES_OWED.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Wait, at most `limit`, for the connection threads to write the replies
/// the loop has given them.
fn wait_for_control_replies(limit: Duration) {
    let deadline = Instant::now() + limit;
    while CONTROL_REPLIES_OWED.load(Ordering::Acquire) > 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(2));
    }
}

fn serve_control(stream: std::net::TcpStream, key: &str, tx: mpsc::Sender<Msg>, globals: &Globals) {
    use std::io::BufRead;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut w = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    clear_inherit_socket(&w);
    let mut r = io::BufReader::new(stream);
    let mut line = String::new();
    if r.read_line(&mut line).is_err() {
        return;
    }
    if line.trim_end().strip_prefix("AUTH ") != Some(key) {
        // Half-close and drain so the refusal is not lost to an RST (#809).
        let _ = w.write_all(b"ERROR: Invalid session key\n");
        let _ = w.flush();
        let _ = w.shutdown(std::net::Shutdown::Write);
        let _ = r.get_ref().set_read_timeout(Some(Duration::from_millis(250)));
        let mut sink = [0u8; 4096];
        while let Ok(k) = io::Read::read(&mut r, &mut sink) {
            if k == 0 {
                break;
            }
        }
        return;
    }
    line.clear();
    if r.read_line(&mut line).is_err() {
        return;
    }
    let cmd = match line.trim() {
        "ping" => ControlCmd::Ping,
        "hold" => ControlCmd::Hold,
        "release" => ControlCmd::Release,
        other if other.starts_with("pane-session ") => {
            match super::pane_session_request_id(other) {
                Some(id) => ControlCmd::PaneSession(id),
                None => {
                    let _ = w.write_all(reply::reply_text(&Outcome::Unsupported(other.to_string())).as_bytes());
                    return;
                }
            }
        }
        "new-session" | "forwarded-session" => {
            if line.trim() == "forwarded-session" && !take_forward() {
                let _ = w.write_all(reply::reply_text(&Outcome::Failed(FORWARD_NOT_EXPECTED.into())).as_bytes());
                return;
            }
            let mut fields: Vec<(String, String)> = Vec::new();
            loop {
                line.clear();
                match r.read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
                let l = line.trim_end_matches(['\r', '\n']);
                if l == "end" {
                    break;
                }
                if let Some((k, v)) = l.split_once('=') {
                    fields.push((k.to_string(), router::decode_field(v)));
                }
            }
            // `group` is the shared CLI's `-t` (session groups); the per
            // field parser ignores names it does not know.
            let group = fields.iter().rev().find(|(k, _)| k == "group").map(|(_, v)| v.clone());
            let args = Box::new(router::new_session_args_from_fields(&fields));
            match group {
                Some(g) => ControlCmd::NewGroupedSession(args, g),
                None => ControlCmd::NewSession(args),
            }
        }
        other => {
            let _ = w.write_all(reply::reply_text(&Outcome::Unsupported(other.to_string())).as_bytes());
            return;
        }
    };
    let (rtx, rrx) = mpsc::channel::<Outcome>();
    CONTROL_REPLIES_OWED.fetch_add(1, Ordering::AcqRel);
    let _owed = OwedReply;
    if tx.send(Msg::Control(cmd, rtx)).is_err() {
        let _ = w.write_all(reply::reply_text(&Outcome::Failed("server is shutting down".into())).as_bytes());
        return;
    }
    let outcome = rrx
        .recv_timeout(Duration::from_secs(60))
        .unwrap_or_else(|_| Outcome::Failed("no response from server (timed out)".into()));
    // The new session has the server wide writes made before it (tmux keeps
    // them once per server, `apply_replayed`); the ones queued while it was
    // made (its own hooks' for the other sessions, others' for it) are
    // delivered from this thread's wait, so the loop is free to serve them,
    // before the CLI hears it was made.
    if let Outcome::Done(_) = outcome {
        flush_deliveries(globals);
    }
    let mut text = String::from("OK\n");
    text.push_str(&reply::reply_text(&outcome));
    let _ = w.write_all(text.as_bytes());
    let _ = w.flush();
    let _ = w.shutdown(std::net::Shutdown::Write);
}

/// Every window of the server: its id, the sessions that show it (a group's
/// members all show the holder's windows) and its name.
pub(crate) type WindowSeen = BTreeMap<usize, (Vec<usize>, String)>;

fn window_seen(sessions: &BTreeMap<usize, Session>, groups: &Groups) -> WindowSeen {
    let mut out = WindowSeen::new();
    for sid in sessions.keys() {
        let Some(h) = sessions.get(&groups.holder_of(*sid)) else { continue };
        for w in &h.app.windows {
            out.entry(w.id).or_insert_with(|| (Vec::new(), w.name.clone())).0.push(*sid);
        }
    }
    out
}

/// What the -CC clients of session `sid` hear about windows of the OTHER
/// sessions between two looks at the server's windows (tmux
/// control-notify.c control_window_linked_cb / _unlinked_cb / _renamed_cb):
/// `%unlinked-window-add` for a new window `sid` does not show,
/// `%unlinked-window-close` for one that went, `%unlinked-window-renamed`
/// for a new name. A window `sid` shows is its own session's business
/// (`control::sync_window_changes`, the rename hook); a window that moved
/// between two other sessions is still a window `sid` does not show.
pub(crate) fn unlinked_notifications(before: &WindowSeen, after: &WindowSeen, sid: usize) -> Vec<crate::types::ControlNotification> {
    use crate::types::ControlNotification as N;
    let mut out = Vec::new();
    for (id, (had, _)) in before {
        if !after.contains_key(id) && !had.contains(&sid) {
            out.push(N::UnlinkedWindowClose { window_id: *id });
        }
    }
    for (id, (has, name)) in after {
        if has.contains(&sid) {
            continue;
        }
        match before.get(id) {
            None => out.push(N::UnlinkedWindowAdd { window_id: *id }),
            Some((_, old)) if old != name => out.push(N::UnlinkedWindowRenamed { window_id: *id, name: name.clone() }),
            Some(_) => {}
        }
    }
    out
}

/// Send the `%unlinked-window-*` lines since the last pass. Nothing is
/// walked while no session has a control client.
fn notify_unlinked_windows(sessions: &BTreeMap<usize, Session>, groups: &Groups, seen: &mut Option<WindowSeen>) {
    if sessions.values().all(|s| s.app.control_clients.is_empty()) {
        *seen = None;
        return;
    }
    let now = window_seen(sessions, groups);
    if let Some(before) = seen.as_ref() {
        if before != &now {
            for (sid, s) in sessions {
                if s.app.control_clients.is_empty() {
                    continue;
                }
                for n in unlinked_notifications(before, &now, *sid) {
                    control::emit_notification(&s.app, n);
                }
            }
        }
    }
    *seen = Some(now);
}

/// The names of the sessions that show pane `%id`: the session whose
/// windows hold it, then the other members of its group (a group's windows
/// sit with its holder between requests). Empty when no session has it.
fn sessions_holding_pane(sessions: &BTreeMap<usize, Session>, groups: &Groups, id: usize) -> Vec<String> {
    let mut names = Vec::new();
    for (sid, s) in sessions {
        if crate::tree::find_pane_by_id_global(&s.app, id).is_none() {
            continue;
        }
        let mut order = vec![*sid];
        order.extend(groups.others(*sid));
        for m in order {
            if let Some(o) = sessions.get(&m) {
                if !names.contains(&o.app.session_name) {
                    names.push(o.app.session_name.clone());
                }
            }
        }
    }
    names
}

// ---------------------------------------------------------------------
// Session groups (#798 stage 3, `new-session -t`). See `groups.rs`.
// ---------------------------------------------------------------------

/// Lend `sid` its group's windows (the holder keeps them between requests).
/// Returns the holder to give them back to with `unlend`, or None when
/// nothing moved (`sid` is in no group or holds them).
fn lend(sessions: &mut BTreeMap<usize, Session>, groups: &Groups, sid: usize) -> Option<usize> {
    let holder = groups.holder_of(sid);
    if holder == sid || !sessions.contains_key(&sid) {
        return None;
    }
    let windows = std::mem::take(&mut sessions.get_mut(&holder)?.app.windows);
    if let Some(s) = sessions.get_mut(&sid) {
        s.app.windows = windows;
    }
    Some(holder)
}

/// Give the windows `lend` moved back to their holder.
fn unlend(sessions: &mut BTreeMap<usize, Session>, sid: usize, holder: Option<usize>) {
    let Some(holder) = holder else { return };
    let windows = match sessions.get_mut(&sid) {
        Some(s) => std::mem::take(&mut s.app.windows),
        None => return,
    };
    match sessions.get_mut(&holder) {
        Some(h) => h.app.windows = windows,
        // The holder is gone (cannot happen: a holder that ends hands its
        // windows over first); keep them where they are rather than drop
        // live panes.
        None => {
            if let Some(s) = sessions.get_mut(&sid) {
                s.app.windows = windows;
            }
        }
    }
}

/// The group formats of `sid` (`groups::GroupView`), None in no group.
fn group_view(sessions: &BTreeMap<usize, Session>, groups: &Groups, sid: usize) -> Option<groups::GroupView> {
    let g = groups.of(sid)?;
    let mut view = groups::GroupView { size: g.members.len(), ..Default::default() };
    for m in &g.members {
        if let Some(s) = sessions.get(m) {
            view.names.push(s.app.session_name.clone());
            let n = s.app.client_registry.len();
            view.attached += n;
            for _ in 0..n {
                view.attached_names.push(s.app.session_name.clone());
            }
        }
    }
    Some(view)
}

fn window_ids(app: &AppState) -> Vec<usize> {
    app.windows.iter().map(|w| w.id).collect()
}

/// `run_request` for session `sid`, with its group's windows lent when it is
/// grouped. After it, the other members stay on their own current and last
/// window wherever the window list moved them (`groups::fix_position`), and
/// redraw when the windows changed, or when `propagate` (a request that may
/// change what they show). None when `sid` is not a session of the server.
#[allow(clippy::too_many_arguments)]
fn run_in<F>(
    sessions: &mut BTreeMap<usize, Session>,
    groups: &Groups,
    sid: usize,
    ids: &mut ServerIds,
    bufs: &mut ServerBuffers,
    ns: &Option<String>,
    propagate: bool,
    f: F,
) -> Option<Flow>
where
    F: FnOnce(&mut AppState, &mut SessionLoop) -> io::Result<Flow>,
{
    if groups.of(sid).is_none() {
        let s = sessions.get_mut(&sid)?;
        return Some(run_request(s, ids, bufs, ns, f));
    }
    if !sessions.contains_key(&sid) {
        return None;
    }
    let view = group_view(sessions, groups, sid);
    let held = lend(sessions, groups, sid);
    let (flow, before, after, indices) = {
        let s = sessions.get_mut(&sid)?;
        let before = window_ids(&s.app);
        let indices_before = s.app.window_indices.clone();
        groups::set_current_view(view);
        let flow = run_request(s, ids, bufs, ns, f);
        groups::set_current_view(None);
        // The group's windows are one list, so their numbers are one list
        // too (tmux session_group_synchronize_from copies the winlinks with
        // their indices). Each member keeps `window_indices` in its own
        // AppState, so a move or a new window in one member gave the others
        // other numbers: K showed 0 1 2 while K2 showed 0 5 8 (round 23,
        // measured on master 064498ec). The member that ran the request
        // hands its numbers to the others when they changed.
        let indices = (s.app.window_indices != indices_before || window_ids(&s.app) != before)
            .then(|| s.app.window_indices.clone());
        (flow, before, window_ids(&s.app), indices)
    };
    unlend(sessions, sid, held);
    let changed = before != after;
    for other in groups.others(sid) {
        if let Some(m) = sessions.get_mut(&other) {
            if let Some(ref idx) = indices {
                m.app.window_indices = idx.clone();
            }
            if changed {
                let (active, last) =
                    groups::fix_position(&before, &after, m.app.active_idx, m.app.last_window_idx);
                m.app.active_idx = active;
                m.app.last_window_idx = last;
            }
            if changed || propagate {
                m.lp.state_dirty = true;
                m.lp.meta_dirty = true;
            }
        }
    }
    Some(flow)
}

/// The sessions to end after a pass, with the group rules applied: a member
/// whose group has no window left takes every member with it (tmux
/// server_destroy_session_group); each ending member leaves its group, and
/// when it held the windows they go to the next member first, so ending it
/// kills none of the panes the others still show.
fn end_group_members(
    sessions: &mut BTreeMap<usize, Session>,
    groups: &mut Groups,
    mut ended: Vec<(usize, &'static str)>,
) -> Vec<(usize, &'static str)> {
    let mut i = 0;
    while i < ended.len() {
        let sid = ended[i].0;
        // `kill-session -g`: every member of the group ends with it.
        let killed_group = ended[i].1 == "kill-session"
            && sessions.get(&sid).is_some_and(|s| take_group_kill(&s.app.session_name));
        if killed_group {
            for m in groups.members(sid) {
                if !ended.iter().any(|(e, _)| *e == m) {
                    ended.push((m, "kill-session"));
                }
            }
        }
        if groups.of(sid).is_some() {
            let holder = groups.holder_of(sid);
            let empty = sessions.get(&holder).map_or(true, |h| h.app.windows.is_empty());
            if empty {
                for m in groups.members(sid) {
                    if !ended.iter().any(|(e, _)| *e == m) {
                        ended.push((m, "group-empty"));
                    }
                }
            }
        }
        i += 1;
    }
    for (sid, _) in &ended {
        if let Some(next) = groups.leave(*sid) {
            let windows = sessions
                .get_mut(sid)
                .map(|s| std::mem::take(&mut s.app.windows))
                .unwrap_or_default();
            if let Some(n) = sessions.get_mut(&next) {
                n.app.windows = windows;
                n.lp.state_dirty = true;
                n.lp.meta_dirty = true;
            }
        }
    }
    ended
}

/// `new-session -t TARGET` (cmd-new-session.c): the new session joins the
/// group of the session TARGET names (made, and named after that session,
/// when it has none) and shows its windows, starting on the first; when
/// TARGET names no session it joins the group of that name, or starts one
/// with a window of its own. Without `-s` it is named `<group>-<id>`.
/// Returns the reply text, as for any new-session.
#[allow(clippy::too_many_arguments)]
fn create_grouped_session(
    sessions: &mut BTreeMap<usize, Session>,
    groups: &mut Groups,
    args: &NewSessionArgs,
    target: &str,
    ids: &mut ServerIds,
    bufs: &mut ServerBuffers,
    ns: &Option<String>,
    msg_tx: &mpsc::Sender<Msg>,
    pty_system: &dyn portable_pty::PtySystem,
    globals: &Arc<Globals>,
) -> Result<String, String> {
    let spec = groups::target_spec(target);
    let with = {
        let refs: Vec<route::SessionRef<'_>> = sessions
            .iter()
            .map(|(k, s)| route::SessionRef { sid: *k, name: &s.app.session_name, base: "" })
            .collect();
        route::find_session(spec, &refs)
    };
    let (prefix, has_windows) = match with {
        Some(w) => {
            let name = match groups.of(w) {
                Some(g) => g.name.clone(),
                None => sessions.get(&w).map(|s| s.app.session_name.clone()).unwrap_or_default(),
            };
            (name, true)
        }
        None => match groups.by_name(spec) {
            Some(g) => (g.name.clone(), true),
            None => {
                // session.c session_check_name: tmux refuses what cannot be
                // a target (empty, or holding ':' or '.').
                if spec.is_empty() || spec.contains(':') || spec.contains('.') {
                    return Err(format!("invalid session group name: {}", target));
                }
                (spec.to_string(), false)
            }
        },
    };
    let start = GroupStart { name_prefix: Some(prefix.clone()), no_first_window: has_windows, held: false };
    let s = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        create_session_opts(args, &start, ids, bufs, ns, msg_tx, pty_system, globals)
    }))
    .unwrap_or_else(|_| Err("create session failed: internal error (see crash.log)".to_string()))?;
    let sid = s.app.session_id;
    sessions.insert(sid, s);
    let (group_name, _holder) = groups.join(with, &prefix, sid);
    for m in groups.members(sid) {
        if let Some(ms) = sessions.get_mut(&m) {
            ms.app.session_group = Some(group_name.clone());
            ms.lp.meta_dirty = true;
            ms.lp.state_dirty = true;
        }
    }
    if let Some(ns_) = sessions.get_mut(&sid) {
        // The first window of the group (cmd-new-session.c session_select
        // of RB_MIN), no last window.
        ns_.app.active_idx = 0;
        ns_.app.last_window_idx = crate::types::NO_LAST_WINDOW;
    }
    if has_windows {
        // Now that it shows the group's windows: its size, and the hook a
        // first window of its own would have fired after.
        let flow = run_in(sessions, groups, sid, ids, bufs, ns, false, |app, _lp| {
            resize_all_panes(app);
            crate::commands::fire_hooks(app, "session-created");
            Ok(Flow::Continue)
        });
        if flow == Some(Flow::EndSession) {
            return Err("create session failed: internal error (see crash.log)".to_string());
        }
    }
    let held = lend(sessions, groups, sid);
    let text = sessions
        .get(&sid)
        .map(|s| new_session_output_guarded(&s.app, args))
        .unwrap_or_default();
    unlend(sessions, sid, held);
    Ok(text)
}

/// The panes' new output as `%output` for every control client of the
/// server, once per loop pass: run_server's `control::flush_pane_output`
/// (control.rs at a68ea17f), copied for many sessions. The ring of a pane is
/// drained once, and its output goes to the control clients of every session
/// that shows the pane (the members of a group share their windows). The
/// rings consumed are the panes of every session with a control client, set
/// once per pass, since the consumed set is one per process.
fn flush_control_output(sessions: &mut BTreeMap<usize, Session>, groups: &Groups) {
    use crate::control::GateEnqueue;
    use crate::types::ControlNotification;
    let with_clients: Vec<usize> = sessions
        .iter()
        .filter(|(_, s)| !s.app.control_clients.is_empty())
        .map(|(k, _)| *k)
        .collect();
    let present = !with_clients.is_empty();
    let was = crate::control_ring::CONTROL_CLIENTS_PRESENT.swap(present, Ordering::AcqRel);
    if !present {
        if was {
            crate::control_ring::set_consumed(&[], false);
        }
        return;
    }
    let mut holders: Vec<usize> = with_clients.iter().map(|s| groups.holder_of(*s)).collect();
    holders.sort_unstable();
    holders.dedup();
    let rings: Vec<(usize, Vec<(usize, crate::control_ring::Ring)>)> = holders
        .iter()
        .filter_map(|h| sessions.get(h).map(|s| (*h, control::tree_rings(&s.app))))
        .collect();
    {
        let refs: Vec<&crate::control_ring::Ring> =
            rings.iter().flat_map(|(_, r)| r.iter().map(|x| &x.1)).collect();
        crate::control_ring::set_consumed(&refs, false);
    }
    let tui_attached = with_clients
        .iter()
        .any(|sid| sessions[sid].app.client_registry.values().any(|c| !c.is_control));
    let all_behind = !tui_attached
        && with_clients.iter().all(|sid| {
            sessions[sid]
                .app
                .control_clients
                .values()
                .all(|c| c.output_gate.queued_bytes() >= control::CONTROL_QUEUE_HIGH)
        });
    if all_behind {
        return;
    }
    let mut outputs: Vec<(usize, Vec<(usize, Vec<u8>)>)> = Vec::new();
    for (holder, rs) in &rings {
        let mut pane_outputs = Vec::new();
        for (pane_id, ring) in rs {
            let bytes = crate::control_ring::drain(ring);
            if bytes.is_empty() {
                continue;
            }
            for chunk in crate::control_ring::chunks(bytes) {
                pane_outputs.push((*pane_id, chunk));
            }
        }
        outputs.push((*holder, pane_outputs));
    }
    crate::control_ring::notify_drained();
    if outputs.iter().all(|(_, o)| o.is_empty()) {
        return;
    }
    let now = Instant::now();
    for sid in &with_clients {
        let holder = groups.holder_of(*sid);
        let Some((_, pane_outputs)) = outputs.iter().find(|(h, _)| *h == holder) else { continue };
        let Some(s) = sessions.get_mut(sid) else { continue };
        for (pane_id, data) in pane_outputs {
            for client in s.app.control_clients.values_mut() {
                if client.paused_panes.contains(pane_id) {
                    continue;
                }
                match client.output_gate.enqueue_sized(*pane_id, now, data.len()) {
                    GateEnqueue::Send(seq) => {
                        let sent = client.notification_tx.send(ControlNotification::PaneOutput {
                            pane_id: *pane_id,
                            data: data.clone(),
                            seq,
                            queued_at: now,
                        });
                        if sent.is_err() {
                            client.output_gate.unqueue_sized(*pane_id, seq, data.len());
                        }
                    }
                    GateEnqueue::Paused => {
                        let _ = client.notification_tx.send(ControlNotification::Pause { pane_id: *pane_id });
                    }
                    GateEnqueue::Skip | GateEnqueue::TooFarBehind => {}
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_shared_server_requests.rs"]
mod tests_issue798_shared_server_requests;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue894_897_shared_guards.rs"]
mod tests_issue894_897_shared_guards;

#[cfg(test)]
#[path = "../../../tests-rs/test_pr1047_push_live_title.rs"]
mod test_pr1047_push_live_title;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue897_shared_new_session_size.rs"]
mod tests_issue897_shared_new_session_size;

#[cfg(test)]
#[path = "../../../tests-rs/test_shared_confirm_before.rs"]
mod tests_shared_confirm_before;

#[cfg(test)]
#[path = "../../../tests-rs/test_shared_dropped_requests.rs"]
mod tests_shared_dropped_requests;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_shared_direct_run.rs"]
mod tests_issue798_shared_direct_run;

#[cfg(all(test, windows))]
#[path = "../../../tests-rs/test_enter_send_keys.rs"]
mod tests_enter_send_keys;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_shared_group_inside.rs"]
mod tests_issue798_shared_group_inside;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_shared_hook_writes.rs"]
mod tests_issue798_shared_hook_writes;

#[cfg(test)]
#[path = "../../../tests-rs/test_shared_session_timers.rs"]
mod test_shared_session_timers;

#[cfg(test)]
#[path = "../../../tests-rs/test_shared_new_pane.rs"]
mod tests_shared_new_pane;
