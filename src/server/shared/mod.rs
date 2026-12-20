//! The shared multi session server (issue #798), behind its switch.
//!
//! This module is the ONLY entry into shared mode. Owner ruling
//! (docs/design/multi-session-server.md, top section): the shared server is a
//! switch, everything for it lives behind that switch, and with the switch off
//! psmux runs exactly the code it ran before. So the default path only ever
//! calls the gates below, at the places a server is about to be started, and a
//! gate returns at once when the mode resolves to `per-session`.
//!
//! The switch, step 1 of #798:
//!
//! * `PSMUX_SERVER_MODE` in the environment of the process about to start a
//!   server. `per-session` (the default) or `shared`. Unset, empty or only
//!   whitespace means unset. Case and surrounding spaces are ignored.
//! * otherwise `set -s server-mode <value>` (any `set` / `set-option` flags)
//!   at the top level of the user's config file, the same file and the same
//!   lightweight scan the `warm` and `priority` options use before a server
//!   exists. The last such line wins, as it would when the file is applied.
//! * otherwise `per-session`.
//!
//! The environment outranks the config, like `PSMUX_PRIORITY` outranks
//! `priority`, so a shell can step out of a configured mode without editing a
//! file. Any other value is an error that names the value and the accepted
//! ones, exit 1, and no server is started: a typo must never quietly run the
//! other mode.
//!
//! Step 2 (the child modules): `shared` runs one server process per namespace
//! that holds every session of the namespace (`server.rs`), reached by the CLI
//! through `cli.rs`. It never falls back to per session, and the per session
//! code (run_server, the warm standby) is never entered for it. See
//! docs/design/multi-session-server.md, "Step 2".

use std::io::Write;

pub(crate) mod buffers;
mod groups;
pub(crate) mod ids;
pub(crate) mod registry;
pub(crate) mod reply;
pub(crate) mod route;
pub(crate) mod router;
mod cli;
mod cursor_env;
mod dispatch;
mod frame;
mod moves;
mod refused;
mod server;
mod source;
mod wait_for;

/// The name of the environment switch.
pub const ENV_VAR: &str = "PSMUX_SERVER_MODE";
/// The name of the server option.
pub const OPTION: &str = "server-mode";
/// The accepted values, in the order an error lists them.
pub const VALUES: &[&str] = &["per-session", "shared"];

/// Which kind of server a namespace start should create.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServerMode {
    /// One server process per session: everything psmux did before #798.
    PerSession,
    /// One server per namespace hosting many sessions (tmux's model).
    Shared,
}

impl ServerMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ServerMode::PerSession => "per-session",
            ServerMode::Shared => "shared",
        }
    }
}

/// One value of the switch. `Ok(None)` is "not set" (empty or whitespace).
pub fn parse_value(raw: &str) -> Result<Option<ServerMode>, ()> {
    let v = raw.trim().trim_matches('"').trim_matches('\'').trim();
    if v.is_empty() {
        return Ok(None);
    }
    match v.to_ascii_lowercase().as_str() {
        "per-session" => Ok(Some(ServerMode::PerSession)),
        "shared" => Ok(Some(ServerMode::Shared)),
        _ => Err(()),
    }
}

fn expected() -> String {
    VALUES.join(" or ")
}

fn env_error(raw: &str) -> String {
    format!("{}: unknown value '{}' (expected {})", ENV_VAR, raw.trim(), expected())
}

fn config_error(raw: &str, source: &str) -> String {
    format!(
        "{}: unknown value '{}' in {} (expected {})",
        OPTION,
        raw.trim(),
        source,
        expected()
    )
}

/// The `server-mode` a config file sets, if any. `Ok(None)` when no top level
/// line sets it. `set -u server-mode` resets it to the default.
///
/// Only top level `set` / `set-option` commands are read, a line or a `;`
/// separated piece of one at a time, exactly like the CLI's existing peeks at
/// `warm` and `priority`. Lines inside `if-shell` or a sourced file are not
/// seen here; that is documented in the design doc.
pub fn mode_from_config_text(text: &str, source: &str) -> Result<Option<ServerMode>, String> {
    let mut found: Option<ServerMode> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        for piece in line.split(';') {
            let parts: Vec<&str> = piece.split_whitespace().collect();
            if parts.len() < 2 || (parts[0] != "set" && parts[0] != "set-option") {
                continue;
            }
            let mut i = 1;
            let mut unset = false;
            while i < parts.len() && parts[i].starts_with('-') {
                if parts[i].contains('u') {
                    unset = true;
                }
                i += 1;
            }
            if parts.get(i).map(|n| n.trim_matches('"').trim_matches('\'')) != Some(OPTION) {
                continue;
            }
            if unset {
                found = Some(ServerMode::PerSession);
                continue;
            }
            let raw = parts.get(i + 1).copied().unwrap_or("");
            if raw.starts_with('#') || raw.is_empty() {
                return Err(config_error(raw, source));
            }
            match parse_value(raw) {
                Ok(Some(mode)) => found = Some(mode),
                _ => return Err(config_error(raw, source)),
            }
        }
    }
    Ok(found)
}

/// Resolve the mode from an environment value and a config file's text.
/// Pure, so the unit tests can drive every combination.
pub fn resolve(
    env_value: Option<&str>,
    config: Option<(&str, &str)>,
) -> Result<ServerMode, String> {
    if let Some(raw) = env_value {
        match parse_value(raw) {
            Ok(Some(mode)) => return Ok(mode),
            Ok(None) => {}
            Err(()) => return Err(env_error(raw)),
        }
    }
    if let Some((source, text)) = config {
        if let Some(mode) = mode_from_config_text(text, source)? {
            return Ok(mode);
        }
    }
    Ok(ServerMode::PerSession)
}

/// The mode this process would start a server in, from its own environment
/// and the user's config file.
pub fn resolve_for_this_process() -> Result<ServerMode, String> {
    let env_value = std::env::var(ENV_VAR).ok();
    // Fast exit for the explicit default: no config read at all.
    if let Some(ref raw) = env_value {
        if let Ok(Some(mode)) = parse_value(raw) {
            return Ok(mode);
        }
    }
    let config_text = crate::config::read_user_config_content();
    let source = std::env::var("PSMUX_CONFIG_FILE").unwrap_or_else(|_| "the config file".to_string());
    resolve(
        env_value.as_deref(),
        config_text.as_deref().map(|t| (source.as_str(), t)),
    )
}

/// The message a start a running server makes on the user's behalf gives when
/// the switch says `shared`: a per session server cannot hand the request to
/// the shared server in step 2, and the shared server does not yet run
/// `new-session` from a hook, key binding or prompt.
/// True only inside the shared server process (PSMUX_SERVER_MODE=shared).
pub fn in_shared_server_process() -> bool {
    server::in_shared_server()
}

/// Whether the startup config being read now (`config::parse_startup_config`)
/// should keep its commands for a source job, as a per session server does.
/// tmux runs the config once, when the server starts (cfg.c start_cfg), so in
/// the shared server only the first session it makes keeps them and runs them
/// (`server::start_startup_config_job`); a later session reads the config as
/// before. False everywhere outside the shared server.
pub fn startup_config_keeps_commands() -> bool {
    server::startup_config_pending()
}

thread_local! {
    /// Set while a later session of the shared server reads the startup
    /// config in place (`config::parse_startup_config`).
    static READING_CONFIG_AGAIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `read` as a later session's in place read of the startup config
/// (r27): its run-shell lines do not run (`config_run_shell_skipped`). Only
/// the shared server calls it (`config::parse_startup_config`, behind its
/// shared check).
pub fn read_config_again<R>(read: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            READING_CONFIG_AGAIN.with(|c| c.set(false));
        }
    }
    READING_CONFIG_AGAIN.with(|c| c.set(true));
    let _reset = Reset;
    read()
}

/// Whether a startup config `run-shell` line is skipped (r27). tmux runs the
/// config once, when the server starts (cfg.c start_cfg), so its run-shell
/// runs once: the shared server's first session runs it in its startup job,
/// and a later session, which reads the config again for its options and
/// bindings, does not start it again (a config's `run-shell "tmux set -ga
/// @runs x"` left `xx` in the server's one global options). A runtime
/// `source-file` in any session still runs it. False at the first check
/// outside the shared server.
pub fn config_run_shell_skipped() -> bool {
    server::in_shared_server() && READING_CONFIG_AGAIN.with(|c| c.get())
}

/// The raw flag `read_config_again` sets (tests only).
#[cfg(test)]
pub(crate) fn reading_config_again() -> bool {
    READING_CONFIG_AGAIN.with(|c| c.get())
}

pub fn not_available_message() -> String {
    if server::in_shared_server() {
        "shared server mode: new-session from a hook or the config is not supported yet \
         (#798 step 3); run psmux new-session from a shell, a key binding or the prompt"
            .to_string()
    } else {
        "shared server mode cannot start a session from inside a per-session server (#798); \
         run psmux new-session from a shell, or unset PSMUX_SERVER_MODE"
            .to_string()
    }
}

/// The argument the shared CLI passes to `psmux server` to start the shared
/// server. The switch itself is never planted in the server's environment, so
/// pane shells inherit exactly the environment the user had.
pub const SHARED_SERVER_ARG: &str = "--shared-server";

fn this_process_is_shared_server() -> bool {
    std::env::args().any(|a| a == SHARED_SERVER_ARG)
}

fn die(msg: &str) -> ! {
    let _ = std::io::stdout().flush();
    eprintln!("psmux: {}", msg);
    std::process::exit(1);
}

/// Called by the CLI where it is about to start a server (or claim the warm
/// standby, which is a per session server). Returns only for `per-session`,
/// and then the caller runs exactly the code it always ran.
///
/// `shared` is entered here and never comes back: it must not be served by a
/// per session server, the warm standby included. In step 1 it reports that
/// the mode is not built yet.
pub fn gate_server_start(ns: Option<&str>) {
    match resolve_for_this_process() {
        Ok(ServerMode::PerSession) => {}
        Ok(ServerMode::Shared) => cli::run(ns),
        Err(e) => die(&e),
    }
}

/// The same decision for a start a running server makes on a user's behalf
/// (`new-session` from a binding, the command prompt or a persistent client),
/// where exiting is not an option: `Err` carries the message to show, and the
/// caller starts and claims nothing. With the switch at `per-session` the
/// caller goes on exactly as before.
pub fn check_server_start() -> Result<(), String> {
    match resolve_for_this_process() {
        // The per session path runs exactly master's instructions: no shared
        // check of any kind comes before this arm (owner ruling, #798).
        Ok(ServerMode::PerSession) => Ok(()),
        Ok(ServerMode::Shared) => {
            // #798 step 3: inside the shared server (started under the
            // switch, so it resolves Shared here), a start asked for on a
            // connection thread (a key binding's or the prompt's new-session,
            // which the protocol handler runs there) goes on: the
            // `psmux server -s NAME` process it spawns hands the session to
            // this server (`gate_server_process`) and the thread waits for the
            // session's files while the loop makes it. On the loop thread (a
            // hook's `new-session`), the caller cannot wait for the session,
            // because only this same thread can make it. Thus the
            // `new-session` arm puts that start in the queue of the loop
            // (`queue_loop_start`), and the start does not come here. A start
            // comes here on the loop thread only when the mode that the arm
            // read was not `shared`. If this read gives `shared`, the function
            // returns the error. Should the
            // shared server ever resolve PerSession (the config flipped while
            // it runs), the arm above answers Ok exactly as master does.
            if server::in_shared_server() && !server::on_loop_thread() {
                server::expect_forward();
                return Ok(());
            }
            Err(not_available_message())
        }
        Err(e) => Err(e),
    }
}

/// `new-session -t GROUP` run by the in server arm (commands.rs) of the
/// shared server: a binding, the prompt or a hook (#798). True when this
/// function took the line; false outside the shared server (first check, so
/// a per session server goes on with master's arm unchanged) and for a line
/// without `-t`.
pub fn new_grouped_session_inside(app: &mut crate::types::AppState, parts: &[&str]) -> bool {
    if !server::in_shared_server() {
        return false;
    }
    if !matches!(resolve_for_this_process(), Ok(ServerMode::Shared)) {
        return false;
    }
    cli::start_grouped_inside(app, parts)
}

/// `new-session -t GROUP` on a connection of the shared server (connection.rs
/// arm: a binding's or the prompt's line from an attached client). None
/// outside the shared server (first check, so a per session server's arm
/// runs exactly master's code) and for a line without `-t`; otherwise the new
/// session's name and whether `-d` was given, or the error to report.
pub fn grouped_start_on_connection(words: &[String]) -> Option<Result<(String, bool), String>> {
    if !server::in_shared_server() {
        return None;
    }
    if !matches!(resolve_for_this_process(), Ok(ServerMode::Shared)) {
        return None;
    }
    cli::start_grouped_on_connection(words)
}

/// `kill-session -g` run by the in server arm (commands.rs) of the shared
/// server: marks the session so the loop ends its whole group with it
/// (tmux cmd-kill-session.c). Does nothing outside the shared server.
/// `args` are the words after the command name.
pub fn note_group_kill(session_name: &str, args: &[&str]) {
    if !server::in_shared_server() {
        return;
    }
    if groups::kill_session_wants_group(args) {
        server::mark_group_kill(session_name);
    }
}

/// A config line `config::parse_config_line` is about to apply in place.
/// Inside the shared server, while a runtime `source-file` parses, its server
/// wide writes are noted so every session gets them (`source`). Does nothing
/// outside the shared server.
pub fn note_config_line(line: &str) {
    if !server::in_shared_server() {
        return;
    }
    source::note_applied_line(line);
}

/// `kill-session -g` on a connection of the shared server (connection.rs
/// arm): marks the session it ends so the loop ends its group too. `words`
/// are the command's own words. Does nothing outside the shared server.
pub fn note_group_kill_on_connection(words: &[String]) {
    if !server::in_shared_server() {
        return;
    }
    server::note_group_kill_on_connection(words);
}

/// A command an attached client sent (connection.rs, persistent connections
/// only, write commands only), as its words: its server wide writes go to
/// every other session of the shared server first, as the CLI's and a
/// hook's do. Its first act is one thread-local read, false on every thread
/// but a shared server's attached client connection, so outside the shared
/// server it does nothing else.
pub fn spread_connection_line(words: &[String]) {
    if !server::connection_spreads() {
        return;
    }
    server::spread_connection_line(&crate::command_alias::command_line(words));
}

/// Whether a shared server already answered this connection's AUTH with
/// `OK` (#798 step 2b), clearing it: the protocol handler (connection.rs)
/// then writes no second one. One thread-local read, false on every thread
/// of a per session server.
pub fn take_pre_acked() -> bool {
    server::take_pre_acked()
}

/// The line the CLI's `kill-session` sends the session (main.rs): master's
/// `kill-session` unless `-g` is given AND the switch says shared, when it is
/// `kill-session -g` for the shared server to end the group. The flags are
/// read first, so a line without `-g` reads nothing else.
pub fn cli_kill_session_line<S: AsRef<str>>(args: &[S]) -> &'static str {
    if !groups::kill_session_wants_group(args) {
        return "kill-session\n";
    }
    match resolve_for_this_process() {
        Ok(ServerMode::Shared) => "kill-session -g\n",
        _ => "kill-session\n",
    }
}

pub fn queue_loop_start(
    name: Option<&str>,
    window_name: Option<&str>,
    start_dir: Option<&str>,
    command: Option<&str>,
    env: &[(String, String)],
    size: (u16, u16),
    hook_sid: usize,
) -> bool {
    if !server::in_shared_server() || !server::on_loop_thread() {
        return false;
    }
    if !matches!(resolve_for_this_process(), Ok(ServerMode::Shared)) {
        return false;
    }
    let (width, height) = size;
    let sized = width > 1 && height > 1;
    server::queue_start(
        hook_sid,
        router::NewSessionArgs {
            name: name.map(str::to_string),
            window_name: window_name.map(str::to_string),
            start_dir: start_dir.map(str::to_string),
            command: command.map(str::to_string),
            env: env.to_vec(),
            width: sized.then_some(width),
            height: sized.then_some(height),
            ..Default::default()
        },
    );
    true
}

/// The session a CLI typed in a pane goes to when it names none (main.rs),
/// round 24. `found` is the session the pane's `$TMUX` names (or None when
/// that session ended). tmux takes the current pane from TMUX_PANE
/// (cmd-find.c cmd_find_from_client), so a pane that moved to another
/// session of its server answers for the session that holds it now. Only a
/// pane of this namespace's live shared server asks that server; `found`
/// comes back unchanged in every other case, so a per session server's
/// panes route exactly as before.
pub fn cli_pane_session(ns: Option<&str>, tmux_env: Option<&str>, found: Option<String>) -> Option<String> {
    let Some(tmux) = tmux_env else { return found };
    let Some(id) = std::env::var("TMUX_PANE").ok().and_then(|p| pane_id_of_env(&p)) else { return found };
    let Some(marker) = registry::live_marker(ns) else { return found };
    let ours = match tmux_server_pid(tmux) {
        Some(pid) => pid == marker.pid,
        // A `-S` server's $TMUX holds its path, not its pid: the session it
        // names must be one of the shared server's.
        None => found.as_deref().is_some_and(|base| {
            std::fs::read_to_string(crate::paths::pid_file(base))
                .ok()
                .and_then(|t| crate::session::parse_pid_file_contents(t.trim()))
                .is_some_and(|(pid, _)| pid == marker.pid)
        }),
    };
    if !ours {
        return found;
    }
    match cli::control_request(&marker, &[format!("pane-session {id}")]) {
        Ok(text) => pane_session_choice(ns, &text, found),
        Err(_) => found,
    }
}

/// `%N` of a TMUX_PANE value.
pub fn pane_id_of_env(v: &str) -> Option<usize> {
    v.trim().strip_prefix('%')?.parse().ok()
}

/// The server pid of a `$TMUX` value `/tmp/psmux-<pid>/<ns>,<port>,<idx>`.
pub fn tmux_server_pid(tmux: &str) -> Option<u32> {
    let path = tmux.split(',').next()?;
    let rest = path.strip_prefix("/tmp/psmux-")?;
    rest.split('/').next()?.parse().ok()
}

/// The pane id of a `pane-session N` control line.
pub fn pane_session_request_id(line: &str) -> Option<usize> {
    line.trim().strip_prefix("pane-session ")?.trim().parse().ok()
}

/// Pick the session from the server's `pane-session` answer (session names,
/// one a line, the one holding the pane first, then its group): `found`
/// when it is one of them (a grouped session keeps its own), else the
/// first. No answer (the pane is gone) keeps `found`.
pub fn pane_session_choice(ns: Option<&str>, answer: &str, found: Option<String>) -> Option<String> {
    let bases: Vec<String> = answer
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|name| cli::session_base(ns, name))
        .collect();
    match bases.first() {
        None => found,
        Some(_) if found.as_ref().is_some_and(|f| bases.contains(f)) => found,
        Some(first) => Some(first.clone()),
    }
}

/// The CLI's join-pane / move-pane between two sessions (main.rs), round 23:
/// the `-s` to send the target session's listener when ONE live shared
/// server holds both sessions (their `.pid` anchors name the namespace's
/// shared server), so the server moves the pane in process (`across`)
/// instead of the CLI extracting it into a proxy pane. The source keeps its
/// session: `src_base` (the source session's registry base) is prefixed to a
/// `-s` that names none. None in every other case, which leaves the CLI's
/// cross session path exactly as it was.
pub fn cli_join_in_process(ns: Option<&str>, src_base: &str, tgt_base: &str, source_spec: &str) -> Option<String> {
    let marker = registry::live_marker(ns)?;
    let pid_of = |base: &str| {
        std::fs::read_to_string(crate::paths::pid_file(base))
            .ok()
            .and_then(|text| crate::session::parse_pid_file_contents(text.trim()))
            .map(|(pid, _)| pid)
    };
    if pid_of(src_base) != Some(marker.pid) || pid_of(tgt_base) != Some(marker.pid) {
        return None;
    }
    Some(cli_join_source(src_base, source_spec))
}

/// `cli_join_in_process`'s `-s`: `source_spec` when it names its session or
/// is a server wide `%N` / `@N`, else the same window and pane in `src_base`.
pub fn cli_join_source(src_base: &str, source_spec: &str) -> String {
    let t = source_spec.trim();
    if moves::session_part(t).is_some() || crate::cli::strip_exact_match_prefix(t).starts_with(['%', '@']) {
        return t.to_string();
    }
    let half = if t.is_empty() { ":".to_string() } else { crate::cross_session::window_pane_half(t) };
    format!("{}{}", src_base, half)
}

pub fn run_in_other_session(app: &crate::types::AppState, parts: &[&str], cmd: &str) -> bool {
    if !server::in_shared_server() || !server::on_loop_thread() {
        return false;
    }
    // A hook's server wide write (`set -g`, `set-hook -g`, `setenv -g`,
    // `bind`) is the server's in tmux, so it reaches every session, as the
    // same line typed at the CLI does (round 25).
    if app.hook_depth > 0 {
        server::spread_hook_writes(app, cmd);
    }
    server::queue_other_session_line(app, parts, cmd)
}

/// Called at the very top of the internal `psmux server` process, the one
/// place every server process starts, however it was spawned (a CLI, another
/// server's `new-session`, the warm standby refill). A process whose switch
/// says anything but `per-session` must not go on to run the per session
/// server, so it exits 1 before it writes a registry file.
pub fn gate_server_process() {
    // The shared server is started by the shared CLI with its own argument,
    // whatever the environment says (the switch may come from the config).
    if this_process_is_shared_server() {
        server::run_from_args();
    }
    match resolve_for_this_process() {
        Ok(ServerMode::PerSession) => {}
        Ok(ServerMode::Shared) => {
            // A namespace with a live shared server: the session this
            // process was asked to run is made there instead (#798 step 3).
            // This is how a shared server's own new-session from a binding or
            // the prompt reaches it (see `check_server_start`).
            cli::forward_server_start();
            die(
                "a per-session server cannot start while server-mode is shared (#798); \
                 psmux new-session starts the shared server",
            )
        }
        Err(e) => die(&e),
    }
}

/// What `show -s server-mode` answers: the mode the running server is in,
/// which is fixed for its life. The option code reads it as
/// `RUNNING_PER_SESSION.into()`; on every per session server that is
/// `per-session`, exactly as in step 1, and in the shared server (step 2),
/// which reuses the same option code, it is `shared`.
#[derive(Clone, Copy, Debug)]
pub struct RunningMode;

/// See [`RunningMode`]. The name is kept from step 1, where only per session
/// servers existed, so the option code reading it is unchanged.
pub const RUNNING_PER_SESSION: RunningMode = RunningMode;

impl RunningMode {
    pub fn as_str(self) -> &'static str {
        if server::in_shared_server() {
            ServerMode::Shared.as_str()
        } else {
            ServerMode::PerSession.as_str()
        }
    }
}

impl From<RunningMode> for String {
    fn from(m: RunningMode) -> String {
        m.as_str().to_string()
    }
}

impl PartialEq<&str> for RunningMode {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

/// `set server-mode VALUE` on a running per session server. The mode is
/// chosen when a server starts and a running server cannot change it, but the
/// startup config (and a later `source-file` of it) naming the mode the server
/// already runs in must not warn, so that value is accepted and changes
/// nothing. It is the value check `set-option` runs (option_catalog
/// validate_option_value) on the CLI and in the server; in step 1 every running
/// server is a per session one, so judging the value there is exact. An unset
/// never reaches here (the option has no catalog default,
/// so `set -u` has nothing to apply) and leaves the mode as it is.
pub fn set_on_running_per_session_server(value: &str) -> Result<(), String> {
    if server::in_shared_server() {
        // The same rule on the shared server, which reuses this option code:
        // naming the mode it runs in is a no op, the other mode is refused.
        return match parse_value(value) {
            Ok(Some(ServerMode::Shared)) => Ok(()),
            Ok(Some(ServerMode::PerSession)) => Err(format!(
                "{} cannot change on a running server: this server runs shared; \
                 set {} or {} before the server starts",
                OPTION, ENV_VAR, OPTION
            )),
            _ => Err(format!("unknown value: {}", value.trim())),
        };
    }
    match parse_value(value) {
        Ok(Some(ServerMode::PerSession)) => Ok(()),
        Ok(None) => Err(format!("unknown value: {}", value.trim())),
        Ok(Some(ServerMode::Shared)) => Err(format!(
            "{} cannot change on a running server: this server runs per-session; \
             set {} or {} before the server starts",
            OPTION, ENV_VAR, OPTION
        )),
        Err(()) => Err(format!("unknown value: {}", value.trim())),
    }
}

/// The `set` line that carries a customize-mode edit (`value`) or reset to
/// default (`None`) of option `name` to the other sessions of the shared
/// server (round 22): `set -s` for a server option, `set -g` for the rest,
/// as tmux's customize-mode writes the global options.
pub(crate) fn customize_write(_app: &crate::types::AppState, name: &str, value: Option<&str>) -> String {
    let server = crate::server::option_catalog::option_definition(name)
        .is_some_and(|d| d.scope.as_str() == "server");
    let flag = if server { "-s" } else { "-g" };
    match value {
        Some(v) => format!("set {} {} {}", flag, crate::util::quote_arg_if_needed(name), crate::util::quote_arg_if_needed(v)),
        None => format!("set {}u {}", flag, crate::util::quote_arg_if_needed(name)),
    }
}

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_shared_menus_shell.rs"]
mod tests_issue798_shared_menus_shell;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_server_mode_switch.rs"]
mod tests_issue798_server_mode_switch;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_shared_server.rs"]
mod tests_issue798_shared_server;

#[cfg(test)]
#[path = "../../../tests-rs/test_shared_input_paths.rs"]
mod tests_shared_input_paths;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_shared_config_aliases.rs"]
mod tests_issue798_shared_config_aliases;
