// Multi-binary crate (psmux, pmux, tmux) sharing all modules —
// suppress dead_code warnings for functions only used by a subset of binaries.
#![allow(dead_code)]

mod types;
mod terminal_features;
mod platform;
mod cli;
mod session;
mod session_group;
mod tree;
mod choose_tree;
mod chooser_prompt;
mod customize;
mod style;
mod border_lines;
mod copy_line_numbers;
mod floating;
mod render_state;
mod rendering;
mod config;
mod commands;
mod show_hooks;
mod list_commands;
mod run_shell;
mod pane;
mod pipe_pane;
mod warm_pane_sync;
mod warm_trace;
mod spare_boot;
mod popup;
mod pane_border;
mod clipboard;
mod copy_mode;
mod grid_reader;
mod key_base;
mod mouse_keys;
mod user_keys;
mod copy_prompt;
mod input;
mod extended_keys;
mod layout;
mod window_ops;
mod util;
mod format;
mod strftime;
mod help;
mod server;
mod preview;
mod client;
mod sixel;
mod ssh_input;
mod console_tap;
#[cfg(windows)]
mod console_reader;
mod confirm;
mod debug_log;
mod control;
mod scrollback;
mod control_ring;
mod tmux_passthrough_unwrap;
mod resize_window;
mod proxy_pane;
mod cross_session;
mod cross_session_server;
mod paths;
mod client_env;
mod client_frame_queue;
mod frame_oneshot;
mod timer_res;
mod pty_trace;
mod startup_trace;
mod wsl_path;
mod terminal_overrides;
mod command_alias;
mod prompt_complete;
mod option_array;
mod socket_path;
mod environ;
mod program_status;
mod pane_colours;
mod scroll_on_clear;
mod cursor_colour;
mod style_colours;
mod pane_theme;
mod pane_style;
mod pane_look;
mod clipboard_read;
mod shell_events;
mod clock_style;
mod conpty_host;
mod claude_compat;

use std::io::{self, Write, Read as _, BufRead as _, IsTerminal};
use std::time::Duration;
use std::env;

#[allow(unused_imports)]
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use crossterm::terminal::{enable_raw_mode, disable_raw_mode};
use crossterm::{execute};
use crossterm::event::{EnableMouseCapture, DisableMouseCapture, EnableBracketedPaste, DisableBracketedPaste};

use crate::platform::enable_virtual_terminal_processing;
use crate::cli::{print_help, print_version};
use crate::session::{cleanup_stale_port_files, reap_orphaned_servers, read_session_key, send_control,
    send_control_with_response, resolve_default_session_name};
use crate::rendering::apply_cursor_style;
use crate::server::run_server;
use crate::client::run_remote;

/// Boolean flags the CLI accepts for set-option / set / set-window-option /
/// setw. -t carries a value and never reaches this set; every other character
/// is refused with "unknown flag" and exit 1 (#553).
///
/// tmux 3.4 spells set-option's as "aFgopqst:uUw" (cmd-set-option.c). psmux
/// omits -F there because the CLI forwards the value verbatim and the server
/// expands it, and accepts -s on setw as well, where tmux's own
/// set-window-option table ("aFgoqt:u") has no -s: psmux shares one flag guard
/// across all four spellings, and refusing -s on just the setw alias would be a
/// second, differently shaped hard failure for the tools this change exists to
/// unbreak (#618).
pub(crate) const SET_OPTION_CLI_FLAGS: &str = "aFgopqstuUw";

use crate::ssh_input::{send_mouse_enable, InputSource};

/// Convert a ratatui Color to an ANSI SGR escape sequence.
fn color_to_ansi(c: ratatui::style::Color, fg: bool) -> String {
    use ratatui::style::Color;
    let base = if fg { 30 } else { 40 };
    let bright = if fg { 90 } else { 100 };
    match c {
        Color::Reset => format!("\x1b[{}m", if fg { 39 } else { 49 }),
        Color::Black => format!("\x1b[{}m", base + 0),
        Color::Red => format!("\x1b[{}m", base + 1),
        Color::Green => format!("\x1b[{}m", base + 2),
        Color::Yellow => format!("\x1b[{}m", base + 3),
        Color::Blue => format!("\x1b[{}m", base + 4),
        Color::Magenta => format!("\x1b[{}m", base + 5),
        Color::Cyan => format!("\x1b[{}m", base + 6),
        Color::Gray => format!("\x1b[{}m", base + 7),
        Color::DarkGray => format!("\x1b[{}m", bright + 0),
        Color::LightRed => format!("\x1b[{}m", bright + 1),
        Color::LightGreen => format!("\x1b[{}m", bright + 2),
        Color::LightYellow => format!("\x1b[{}m", bright + 3),
        Color::LightBlue => format!("\x1b[{}m", bright + 4),
        Color::LightMagenta => format!("\x1b[{}m", bright + 5),
        Color::LightCyan => format!("\x1b[{}m", bright + 6),
        Color::White => format!("\x1b[{}m", bright + 7),
        Color::Rgb(r, g, b) => format!("\x1b[{};2;{};{};{}m", if fg { 38 } else { 48 }, r, g, b),
        Color::Indexed(i) => format!("\x1b[{};5;{}m", if fg { 38 } else { 48 }, i),
    }
}

/// Returns Some(true) if the window spec (id, index, or name) exists in the
/// target server, Some(false) if it definitively does not, or None if the server
/// could not be queried (in which case the caller should NOT block the command).
/// Routing uses the already-set PSMUX_TARGET_SESSION (from the global -t parse).
fn cli_window_exists(window_spec: &str) -> Option<bool> {
    // Clear PSMUX_TARGET_FULL for the query: it holds the (possibly bad) target
    // window we are validating, which would otherwise scope list-windows to that
    // nonexistent window and return nothing. We want ALL windows of the session.
    let saved_full = std::env::var("PSMUX_TARGET_FULL").ok();
    std::env::remove_var("PSMUX_TARGET_FULL");
    let resp = crate::session::send_control_with_response(
        "list-windows -F #{window_id}|#{window_index}|#{window_name}\n".to_string(),
    );
    if let Some(v) = saved_full { std::env::set_var("PSMUX_TARGET_FULL", v); }
    let resp = resp.ok()?;
    let mut any = false;
    for line in resp.lines() {
        let line = line.trim();
        if line.is_empty() || line == "OK" { continue; }
        let mut parts = line.splitn(3, '|');
        let id = parts.next().unwrap_or("").trim();
        let idx = parts.next().unwrap_or("").trim();
        let name = parts.next().unwrap_or("").trim();
        // Only count lines that actually look like "@<id>|<index>|<name>".
        if id.starts_with('@') && idx.parse::<usize>().is_ok() {
            any = true;
            if id == window_spec || idx == window_spec || name == window_spec { return Some(true); }
        }
    }
    if any { Some(false) } else { None }
}

/// Returns Some(true)/Some(false) for whether a "%<id>" pane id exists anywhere in
/// the target server, or None if it could not be queried. Uses `list-panes -a`
/// because pane ids are globally unique across windows (a pane index is not, so we
/// only validate the unambiguous %id form to avoid false negatives).
fn cli_pane_id_exists(pane_id: &str) -> Option<bool> {
    let saved_full = std::env::var("PSMUX_TARGET_FULL").ok();
    std::env::remove_var("PSMUX_TARGET_FULL");
    let resp = crate::session::send_control_with_response(
        "list-panes -a -F #{pane_id}\n".to_string(),
    );
    if let Some(v) = saved_full { std::env::set_var("PSMUX_TARGET_FULL", v); }
    let resp = resp.ok()?;
    let mut any = false;
    for line in resp.lines() {
        let line = line.trim();
        if !line.starts_with('%') { continue; }
        any = true;
        if line == pane_id { return Some(true); }
    }
    if any { Some(false) } else { None }
}

/// Returns Some(true)/Some(false) for whether a pane index exists in the ACTIVE
/// window of the target session, or None if it could not be queried. Used for the
/// "<session>.<index>" target form (no explicit window), which refers to the active
/// window. PSMUX_TARGET_FULL is cleared so the query is not scoped to the (possibly
/// nonexistent) target pane.
fn cli_pane_index_exists(idx_spec: &str) -> Option<bool> {
    let saved_full = std::env::var("PSMUX_TARGET_FULL").ok();
    std::env::remove_var("PSMUX_TARGET_FULL");
    let resp = crate::session::send_control_with_response(
        "list-panes -F #{pane_index}\n".to_string(),
    );
    if let Some(v) = saved_full { std::env::set_var("PSMUX_TARGET_FULL", v); }
    let resp = resp.ok()?;
    let mut any = false;
    for line in resp.lines() {
        let line = line.trim();
        if line.parse::<usize>().is_err() { continue; }
        any = true;
        if line == idx_spec { return Some(true); }
    }
    if any { Some(false) } else { None }
}

/// Returns Some(true)/Some(false) for whether pane index `idx_spec` exists in
/// the window identified by `window_spec` (@id, index, or name), or None when
/// the server could not be queried. Uses `list-panes -a` so every row carries
/// its window identity (a bare `list-panes` is scoped to the ACTIVE window,
/// which is not necessarily the target). Issue #554: needed because focus
/// commands (select-pane/select-window) use the permanent focus path, which
/// has no reply channel, so the server-side ValidateTarget check that covers
/// targeted commands never runs for them, so a stale numeric pane index in
/// an explicit window had no error signal at all.
fn cli_pane_index_exists_in_window(window_spec: &str, idx_spec: &str) -> Option<bool> {
    let saved_full = std::env::var("PSMUX_TARGET_FULL").ok();
    std::env::remove_var("PSMUX_TARGET_FULL");
    let resp = crate::session::send_control_with_response(
        "list-panes -a -F #{window_id}|#{window_index}|#{window_name}|#{pane_index}\n".to_string(),
    );
    if let Some(v) = saved_full { std::env::set_var("PSMUX_TARGET_FULL", v); }
    let resp = resp.ok()?;
    let mut any_row = false;
    for line in resp.lines() {
        let line = line.trim();
        if line.is_empty() || line == "OK" { continue; }
        let mut parts = line.splitn(4, '|');
        let id = parts.next().unwrap_or("").trim();
        let widx = parts.next().unwrap_or("").trim();
        let name = parts.next().unwrap_or("").trim();
        let pidx = parts.next().unwrap_or("").trim();
        // Only count lines that look like "@<id>|<index>|<name>|<pane_index>".
        if !id.starts_with('@') || widx.parse::<usize>().is_err() { continue; }
        any_row = true;
        if (id == window_spec || widx == window_spec || name == window_spec) && pidx == idx_spec {
            return Some(true);
        }
    }
    if any_row { Some(false) } else { None }
}

/// Issue #545: validate the window/pane component of the global -t target for
/// commands that require the target to exist. Exits 1 with tmux's diagnostic
/// ("can't find window: X" / "can't find pane: X") when the target
/// definitively does not resolve. Conservative by design: relative/special
/// specifiers (+, -, ^, !, $, {, *, =) are never validated, and an
/// unreachable server (None from the validators) never blocks the command.
/// The server-side ValidateTarget check independently prevents execution
/// against the wrong window for anything not validated here.
/// Return the sessions in this namespace that contain the given `%<id>` pane id.
///
/// psmux runs one server per session and each allocates `%N` from its own
/// counter starting at 1, so `%1` exists in EVERY session simultaneously. tmux
/// makes these ids unique per server, which is what lets an unqualified `-t %N`
/// mean one specific pane there; psmux accepts the syntax but cannot honour the
/// semantics, and routing silently resolved it against whichever session was
/// most recently used (issue #569). Enumerating the namespace is what lets the
/// caller refuse an ambiguous target instead of acting on the wrong pane.
fn cli_sessions_with_pane_id(ns: Option<&str>, pane_id: &str) -> Vec<String> {
    // -s scopes to the whole session rather than the active window, so a pane
    // in a background window still counts.
    cli_sessions_owning_id(ns, cli_id_probe(pane_id), pane_id)
}

/// The window-id counterpart of `cli_sessions_with_pane_id`: the sessions in
/// this namespace that contain the given `@<id>` window id.
///
/// Window ids share the pane ids' per-session allocation, so `@1` exists in
/// every session at once and an unqualified `-t @N` is only answerable by
/// asking who actually owns it (issue #627).
fn cli_sessions_with_window_id(ns: Option<&str>, window_id: &str) -> Vec<String> {
    cli_sessions_owning_id(ns, cli_id_probe(window_id), window_id)
}

/// Ask every session in `ns` to list its ids with `probe` and collect the
/// registry base names whose reply contains `id`.
fn cli_sessions_owning_id(ns: Option<&str>, probe: &[u8], id: &str) -> Vec<String> {
    // Every session is asked at once (a bounded batch at a time), so the
    // cost is one round trip rather than one per session: agent-manager style
    // callers spawn a send-keys per key, and the serial walk added a few ms
    // per extra session. The owners keep the registry's order.
    const BATCH: usize = 16;
    let bases = crate::session::list_session_names_ns(ns);
    let mut found = Vec::new();
    for chunk in bases.chunks(BATCH) {
        let owns: Vec<bool> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|base| scope.spawn(move || cli_session_owns_id(base, probe, id)))
                .collect();
            handles.into_iter().map(|h| h.join().unwrap_or(false)).collect()
        });
        found.extend(chunk.iter().zip(owns).filter(|(_, o)| *o).map(|(b, _)| b.clone()));
    }
    found
}

/// Does the session registered as `base` list `id` in its reply to `probe`?
/// False when it has no port or key file or cannot be reached.
fn cli_session_owns_id(base: &str, probe: &[u8], id: &str) -> bool {
    let Some(port) = std::fs::read_to_string(crate::paths::port_file(base))
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
    else {
        return false;
    };
    let Ok(key) = std::fs::read_to_string(crate::paths::key_file(base)) else {
        return false;
    };
    let addr = format!("127.0.0.1:{}", port);
    crate::session::send_auth_cmd_response(&addr, key.trim(), probe)
        .map(|resp| resp.lines().any(|l| l.trim() == id))
        .unwrap_or(false)
}

/// The probe that lists a session's `%` pane ids or `@` window ids.
fn cli_id_probe(id: &str) -> &'static [u8] {
    if id.starts_with('@') {
        b"list-windows -F #{window_id}\n"
    } else {
        b"list-panes -s -F #{pane_id}\n"
    }
}

/// When the command has a context session (`-t session`, or the caller's
/// pane) and that session owns `id`, it is the answer whoever else owns the
/// id too, so ask it alone first and skip asking the rest of the namespace.
fn cli_context_owns_id(id: &str, target_from_context: bool) -> bool {
    if !target_from_context {
        return false;
    }
    let routed = std::env::var("PSMUX_TARGET_SESSION").unwrap_or_default();
    !routed.is_empty() && cli_session_owns_id(&routed, cli_id_probe(id), id)
}

/// Strip the `-L` namespace prefix off a registry base name so the message
/// names the session the caller can actually type: inside a `-L` namespace the
/// registry base is `<ns>__<session>` but the user addresses the short name.
fn cli_display_session_name(ns: Option<&str>, base: &str) -> String {
    match ns {
        Some(p) => base.strip_prefix(&format!("{}__", p)).unwrap_or(base).to_string(),
        None => base.to_string(),
    }
}

/// What an unqualified `%N`/`@N` target resolved to across the namespace.
enum UnqualifiedId {
    /// Nobody could be asked (no reachable server in the namespace). The caller
    /// falls back to its single-session validator rather than blocking.
    Unknown,
    /// Exactly one session owns the id, and routing now points at it.
    Routed,
    /// The session named by the command context owns the id: leave routing be.
    RoutedOwns,
}

/// Resolve an unqualified `%<id>`/`@<id>` target to the session that owns it
/// (issue #627).
///
/// psmux allocates pane and window ids per session, so an unqualified id is
/// only meaningful when exactly one session in the namespace holds it. The
/// client used to route these by recency alone: `-t %3` in a namespace where
/// only session `alpha` had `%3` was still sent to whichever session was most
/// recently created, and the server, finding no such id, silently expanded the
/// format against its ACTIVE pane and exited 0 (`expand_format_for_pane_by_id`
/// falls back to `expand_format`). A bare `@N` was not validated by the client
/// at all, so it reached the wrong server and came back as a raw
/// `ERROR: can't find window: @N` reply.
///
/// The contract now: a unique owner wins and routing is repointed at it, zero
/// owners is `can't find`, and several owners is refused as ambiguous unless
/// the command context names an owner. The #569 carve-out keeps the ordinary
/// "grab a %id from this session and use it" idiom working. Routing by recency
/// provides no such context (issue #1078).
fn cli_resolve_unqualified_id(
    ns: Option<&str>,
    id: &str,
    kind: &str,
    target_from_context: bool,
) -> UnqualifiedId {
    if cli_context_owns_id(id, target_from_context) {
        return UnqualifiedId::RoutedOwns;
    }
    let owners = if id.starts_with('@') {
        cli_sessions_with_window_id(ns, id)
    } else {
        cli_sessions_with_pane_id(ns, id)
    };
    if owners.is_empty() {
        return UnqualifiedId::Unknown;
    }
    if target_from_context {
        let routed = std::env::var("PSMUX_TARGET_SESSION").unwrap_or_default();
        if owners.contains(&routed) {
            return UnqualifiedId::RoutedOwns;
        }
    }
    if owners.len() == 1 {
        // Unique owner: repoint routing at it. send_control{,_with_response}
        // read PSMUX_TARGET_SESSION at call time, so this is what makes the
        // command land on the session that actually holds the id.
        std::env::set_var("PSMUX_TARGET_SESSION", &owners[0]);
        return UnqualifiedId::Routed;
    }
    cli_exit_ambiguous(ns, kind, id, &owners);
}

/// The refusal for an id several sessions own: exit 1 naming them, so the
/// caller learns to qualify it instead of acting on one picked by recency.
fn cli_exit_ambiguous(ns: Option<&str>, kind: &str, id: &str, owners: &[String]) -> ! {
    let names = owners
        .iter()
        .map(|b| cli_display_session_name(ns, b))
        .collect::<Vec<_>>()
        .join(", ");
    eprintln!(
        "psmux: ambiguous {} id {}: present in sessions {}; qualify as session:window.pane",
        kind, id, names
    );
    std::process::exit(1);
}

/// True for a pane component that names a pane by POSITION rather than identity:
/// `+`/`-` (with an optional repeat count), `!` for the last pane, and the
/// `{...}` symbolic forms such as `{last}`, `{next}`, `{top-left}`.
///
/// These cannot be validated by the CLI, because there is no id or index to look
/// up: only the server, holding the live layout, can say which pane `+` means.
/// Treating them as unresolvable is what makes `-t :.+` work at all. The CLI used
/// to refuse to split them off as a pane component, so `:.+` was read as a WINDOW
/// literally named ".+", and every relative pane target died in the client with
/// "can't find window: .+" without a byte reaching the server, which implements
/// them correctly.
fn is_relative_pane(p: &str) -> bool {
    if p == "!" {
        return true;
    }
    if p.starts_with('{') && p.ends_with('}') && p.len() > 2 {
        return true;
    }
    if let Some(count) = p.strip_prefix(['+', '-']) {
        return count.is_empty() || count.chars().all(|c| c.is_ascii_digit());
    }
    false
}

/// Split an unqualified window-id target into its `@<digits>` window component
/// and optional pane component, matching what `cli::parse_target` accepts for
/// an `@`-prefixed target: `@2`, `@2.0` and `@2.%3`.
///
/// Returns None for anything that is not a well-formed bare window id, so an
/// `@`-prefixed string that `parse_target` would ignore (`@dev`, `@`, `@2x`) is
/// never validated as a window (issue #627).
fn split_bare_window_id(full: &str) -> Option<(&str, Option<&str>)> {
    if !full.starts_with('@') {
        return None;
    }
    let (win_part, pane_part) = match full.find('.') {
        Some(d) => (&full[..d], Some(&full[d + 1..])),
        None => (full, None),
    };
    if win_part.len() < 2 || !win_part[1..].chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((win_part, pane_part.filter(|p| !p.is_empty())))
}

/// The bare `%N` or `@N` a target names with no session part: `%3`, `@2`,
/// `@2.1` and `@2.%3` (the window id, which is what decides the session).
/// Anything else (qualified, relative, a name) is None (issue #1078).
fn bare_id_of_target(target: &str) -> Option<&str> {
    if let Some(digits) = target.strip_prefix('%') {
        return (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())).then_some(target);
    }
    split_bare_window_id(target).map(|(win, _)| win)
}

fn bare_id_kind(id: &str) -> &'static str {
    if id.starts_with('@') { "window" } else { "pane" }
}

/// Commands whose `-t` names a CLIENT (a tty, or `%N` for a control client),
/// which is never a pane id: they keep their own routing (issue #1078).
fn bare_id_target_is_client(cmd: &str) -> bool {
    matches!(
        cmd,
        "switch-client" | "switchc" | "detach-client" | "detach" | "command-prompt"
            | "show-messages" | "showmsgs" | "refresh-client" | "refresh"
            | "suspend-client" | "suspendc" | "lock-client" | "lockc" | "set-buffer"
            | "setb" | "confirm-before" | "confirm" | "display-panes" | "displayp"
    )
}

/// Commands whose `-s` names an existing source pane or window.
fn source_id_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "join-pane" | "joinp" | "move-pane" | "movep" | "swap-pane" | "swapp"
            | "break-pane" | "breakp" | "move-window" | "movew" | "link-window"
            | "linkw" | "swap-window" | "swapw"
    )
}

/// Refuse a bare `-s` id that several sessions own unless the session this
/// command is routed to by context (`-t session`, or the caller's pane) owns
/// it. One or no owner is left to the server, which reports a miss itself.
fn cli_refuse_ambiguous_source(ns: Option<&str>, id: &str, target_from_context: bool) {
    if cli_context_owns_id(id, target_from_context) {
        return;
    }
    let owners = if id.starts_with('@') {
        cli_sessions_with_window_id(ns, id)
    } else {
        cli_sessions_with_pane_id(ns, id)
    };
    if owners.len() < 2 {
        return;
    }
    if target_from_context {
        let routed = std::env::var("PSMUX_TARGET_SESSION").unwrap_or_default();
        if owners.contains(&routed) {
            return;
        }
    }
    cli_exit_ambiguous(ns, bare_id_kind(id), id, &owners);
}

fn cli_validate_window_pane_target(ns: Option<&str>, target_from_context: bool) {
    let full = match std::env::var("PSMUX_TARGET_FULL") {
        Ok(f) if !f.is_empty() => f,
        _ => return,
    };
    let special = |s: &str| matches!(s.chars().next(),
        Some('+') | Some('-') | Some('^') | Some('!') | Some('$') | Some('{') | Some('*') | Some('='));
    // Bare "%<id>" pane target. These ids are NOT unique across a namespace (see
    // cli_sessions_with_pane_id), so an unqualified one can be genuinely
    // unanswerable. But it is only unanswerable when NOTHING decides which
    // session is meant: if exactly one session owns the id that session IS the
    // answer (issue #627). A current pane inside an owner session also resolves
    // it (issue #569). From outside, picking an owner by recency could send the
    // command to a session the caller never named (issue #1078).
    if full.starts_with('%') {
        if let UnqualifiedId::Unknown =
            cli_resolve_unqualified_id(ns, &full, "pane", target_from_context)
        {
            if cli_pane_id_exists(&full) == Some(false) {
                eprintln!("psmux: can't find pane: {}", full);
                std::process::exit(1);
            }
        }
        return;
    }
    // Bare "@<id>" window target, optionally with a ".<pane>" suffix
    // ("@2", "@2.0", "@2.%3" — all forms cli::parse_target accepts). Issue
    // #627: this had NO client-side arm at all, so the target was neither
    // resolved to its owning session nor validated; it was sent to whichever
    // session recency picked and the server's unresolvable-target reply
    // ("ERROR: can't find window: @2") was printed by the caller as ordinary
    // output at exit 0.
    if let Some((win_part, pane_part)) = split_bare_window_id(&full) {
        if let UnqualifiedId::Unknown =
            cli_resolve_unqualified_id(ns, win_part, "window", target_from_context)
        {
            if cli_window_exists(win_part) == Some(false) {
                eprintln!("psmux: can't find window: {}", win_part);
                std::process::exit(1);
            }
        }
        // The pane component is resolved inside the window we just routed
        // to; only the unambiguous %id form is safe to pre-validate here.
        if let Some(p) = pane_part {
            if p.starts_with('%') && cli_pane_id_exists(p) == Some(false) {
                eprintln!("psmux: can't find pane: {}", p);
                std::process::exit(1);
            }
            if p.chars().all(|c| c.is_ascii_digit())
                && cli_pane_index_exists_in_window(win_part, p) == Some(false)
            {
                eprintln!("psmux: can't find pane: {}", p);
                std::process::exit(1);
            }
        }
        return;
    }
    if full.starts_with('@') {
        // An `@`-prefixed target that is not a well-formed window id (e.g. a
        // session literally named "@dev"): leave it to the existing arms.
        return;
    }
    if let Some(ci) = full.find(':') {
        let rest = &full[ci + 1..];
        if rest.is_empty() { return; }
        // Split off a pane component only when it is unambiguous (digits, %id or
        // a relative specifier after the last dot) — window names may
        // legitimately contain dots, and a wrong split would false-error on a
        // real window.
        let (win_part, pane_part): (&str, Option<&str>) = match rest.rfind('.') {
            Some(d) => {
                let p = &rest[d + 1..];
                if !p.is_empty()
                    && (p.starts_with('%')
                        || p.chars().all(|c| c.is_ascii_digit())
                        || is_relative_pane(p))
                {
                    (&rest[..d], Some(p))
                } else {
                    (rest, None)
                }
            }
            None => (rest, None),
        };
        if !win_part.is_empty() && !special(win_part) && cli_window_exists(win_part) == Some(false) {
            eprintln!("psmux: can't find window: {}", win_part);
            std::process::exit(1);
        }
        if let Some(p) = pane_part {
            if is_relative_pane(p) {
                // Nothing to look up: a relative pane names a position in the
                // live layout, which only the server can resolve.
            } else if p.starts_with('%') {
                if cli_pane_id_exists(p) == Some(false) {
                    eprintln!("psmux: can't find pane: {}", p);
                    std::process::exit(1);
                }
            } else if win_part.is_empty() {
                if cli_pane_index_exists(p) == Some(false) {
                    eprintln!("psmux: can't find pane: {}", p);
                    std::process::exit(1);
                }
            } else if !win_part.is_empty()
                && !special(win_part)
                && cli_pane_index_exists_in_window(win_part, p) == Some(false)
            {
                // Numeric pane index inside an explicit window (issue #554).
                // Targeted commands get this from the server-side
                // ValidateTarget check, but focus commands (select-pane)
                // take the permanent focus path with no reply channel, so
                // the CLI must resolve it for an exit-code signal.
                eprintln!("psmux: can't find pane: {}", p);
                std::process::exit(1);
            }
        }
    } else if let Some(dot) = full.rfind('.') {
        // "<session>.<index>" form (no window component): the pane index
        // refers to the active window.
        let pane_part = &full[dot + 1..];
        if pane_part.starts_with('%') {
            if cli_pane_id_exists(pane_part) == Some(false) {
                eprintln!("psmux: can't find pane: {}", pane_part);
                std::process::exit(1);
            }
        } else if !pane_part.is_empty()
            && pane_part.chars().all(|c| c.is_ascii_digit())
            && cli_pane_index_exists(pane_part) == Some(false)
        {
            eprintln!("psmux: can't find pane: {}", full);
            std::process::exit(1);
        }
    }
}

/// Probe whether a session's server is still alive and responding.
/// Returns true only if we can connect+auth (server is up); a connection
/// refusal or a missing port file means the session is gone. A *timeout*
/// returns true — conservative on purpose, so a busy server is never wrongly
/// declared dead (used by kill-session to decide when the kill has landed).
fn probe_session_alive(session_name: &str) -> bool {
    probe_session_alive_inner(session_name, true)
}

/// The same probe, but a connect failure of ANY kind counts as gone.
///
/// The lenient reading (`Err(_) => true`) is right for kill-session, which is
/// waiting for a server it just asked to die. It is wrong for the attach gate.
/// Windows does not reliably answer a connect to an unbound loopback port with
/// a prompt `WSAECONNREFUSED`: the SYN is dropped and retransmitted, so the
/// refusal can take about two seconds to surface and a 500ms probe sees a plain
/// timeout instead. Reading that as "alive" let `attach` commit to a server
/// that was not there, and the client's own connect then failed with whatever
/// the OS happened to report, printed verbatim as
/// `psmux: No connection could be made because the target machine actively
/// refused it. (os error 10061)` (issue #605).
///
/// On loopback a live server always completes the handshake (the kernel accepts
/// into the listen backlog before the app calls accept), which is the same
/// reasoning `session::probe_session_liveness` already documents, so a strict
/// reading cannot starve a healthy-but-busy server.
fn probe_session_alive_strict(session_name: &str) -> bool {
    probe_session_alive_inner(session_name, false)
}

/// A handle on the server behind `port_path`, from its `.pid` anchor, opened
/// only when the recorded creation time proves the pid is still that server
/// (a recycled pid must never be waited on in its place).
fn kill_session_exit_waiter(port_path: &str) -> Option<crate::platform::ExitWaiter> {
    let pid_path = std::path::Path::new(port_path).with_extension("pid");
    let (pid, recorded) = crate::session::parse_pid_file_contents(&std::fs::read_to_string(pid_path).ok()?)?;
    let recorded = recorded?;
    let waiter = crate::platform::ExitWaiter::open(pid)?;
    // Checked after the open, so the handle is known to be the process whose
    // creation time matched.
    if crate::platform::process_kill::process_creation_time(pid)? != recorded {
        return None;
    }
    Some(waiter)
}

fn probe_session_alive_inner(session_name: &str, connect_failure_means_alive: bool) -> bool {
    let path = crate::paths::port_file(session_name);
    let port = match std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse::<u16>().ok()) {
        Some(p) => p,
        None => return false, // no port file → gone
    };
    let addr: std::net::SocketAddr = match format!("127.0.0.1:{}", port).parse() {
        Ok(a) => a,
        Err(_) => return false,
    };
    let key = read_session_key(session_name).unwrap_or_default();
    match std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500)) {
        Ok(mut s) => {
            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = write!(s, "AUTH {}\n", key);
            let _ = write!(s, "session-info\n");
            let _ = s.flush();
            let mut buf = [0u8; 256];
            match std::io::Read::read(&mut s, &mut buf) {
                Ok(n) if n > 0 => String::from_utf8_lossy(&buf[..n]).contains("OK"),
                // Connected but silent. Something IS listening, so the attach
                // will at worst report an auth/read failure rather than a
                // connect error; treat it as alive in both modes.
                _ => true,
            }
        }
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => false, // gone
        Err(_) => connect_failure_means_alive,
    }
}

/// Pick the key-name positional out of a `bind-key` / `unbind-key` argument
/// list, skipping the subcommand itself and the flags that take a value.
/// Returns None when there is no positional yet (the caller then leaves the
/// usage complaint to the server, as before).
fn bind_key_name_arg(cmd_args: &[&String]) -> Option<String> {
    let mut i = 1; // cmd_args[0] is the subcommand
    while i < cmd_args.len() {
        let a = cmd_args[i].as_str();
        match a {
            // Flags that consume the next argument.
            "-T" | "-N" | "-t" => { i += 2; continue; }
            // A bare "-" is a legal key name, not a flag.
            _ if a.starts_with('-') && a.chars().count() > 1 => { i += 1; continue; }
            _ => return Some(cmd_args[i].to_string()),
        }
    }
    None
}

/// Index of the bound COMMAND in a `bind-key` argv: everything after the key.
/// Same flag scan as [`bind_key_name_arg`], one token further on.
fn bind_key_command_start(cmd_args: &[&String]) -> Option<usize> {
    let mut i = 1; // cmd_args[0] is the subcommand
    while i < cmd_args.len() {
        let a = cmd_args[i].as_str();
        match a {
            "-T" | "-N" | "-t" => { i += 2; continue; }
            _ if a.starts_with('-') && a.chars().count() > 1 => { i += 1; continue; }
            _ => return Some(i + 1),
        }
    }
    None
}

/// Issue #635: tmux parses a binding's command list at BIND time
/// (cmd-bind-key.c -> cmd_parse_from_arguments), so `bind-key X kill-window -t`
/// is refused rather than arming a key that silently kills the current window
/// when it is pressed. The server refuses it too, but the CLI arm sends
/// bind-key fire and forget, so that reply never reaches the user: check here
/// as well, exactly like the unknown-key guard beside this one.
fn reject_dangling_bound_command(cmd_args: &[&String]) {
    let Some(start) = bind_key_command_start(cmd_args) else { return };
    if start >= cmd_args.len() { return; }
    let bound: String = cmd_args[start..]
        .iter()
        .map(|s| s.as_str())
        .collect::<Vec<&str>>()
        .join(" ");
    for sub in crate::config::split_chained_commands_pub(&bound) {
        let tokens = crate::commands::parse_command_line(&sub);
        if let Err(e) = crate::cli::validate_command_line_flags(&tokens) {
            eprintln!("ERROR: {}", e);
            std::process::exit(1);
        }
    }
}

/// tmux refuses a key name it cannot parse: cmd-bind-key.c and cmd-unbind-key.c
/// both call `cmdq_error(item, "unknown key: %s", ...)` and exit non-zero.
/// psmux used to forward anything at all to the server, which dropped it in
/// silence -- so a Cyrillic key name (issue #616) and an outright typo were
/// indistinguishable from success. Validate before the command goes on the wire.
fn reject_unknown_key_name(cmd_args: &[&String], _verb: &str) {
    let Some(key) = bind_key_name_arg(cmd_args) else { return };
    // Names tmux accepts and psmux does not model (WheelUpPane and the rest of
    // the mouse family) are NOT typos: those lines are normal in a ported
    // config and psmux has always taken them without complaint. Failing them
    // here would be a regression, not parity.
    if crate::config::is_unmodelled_tmux_key_name(&key) {
        return;
    }
    // Either parser accepting the name is enough: the config route uses
    // parse_key_name and the server route uses parse_key_string, and they
    // recognise slightly different spellings.
    if crate::config::parse_key_name(&key).is_none()
        && crate::config::parse_key_string(&key).is_none()
    {
        eprintln!("unknown key: {}", key);
        std::process::exit(1);
    }
}

fn build_send_paste_control(cmd_args: &[&str]) -> io::Result<String> {
    let mut payload: Option<&str> = None;
    let mut i = 1;
    while i < cmd_args.len() {
        match cmd_args[i] {
            "-t" => {
                i += 1;
                if i >= cmd_args.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "send-paste -t requires a target",
                    ));
                }
            }
            value if payload.is_none() => payload = Some(value),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "send-paste requires exactly one UTF-8 base64 payload",
                ));
            }
        }
        i += 1;
    }

    let payload = payload
        .filter(|value| crate::util::base64_decode(value).is_some())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "send-paste requires exactly one UTF-8 base64 payload",
            )
        })?;
    Ok(format!("send-paste {}\n", payload))
}

/// Send `line` to the server of every live session in the namespace and keep
/// each one that answered, in session name order (issue #724). tmux has one
/// server for all of them; psmux has one per session, so a server wide query
/// is a fan out. The routing variables are restored afterwards.
fn query_every_session(ns: Option<&str>, line: &str) -> Vec<(String, String)> {
    let saved_session = env::var("PSMUX_TARGET_SESSION").ok();
    let saved_full = env::var("PSMUX_TARGET_FULL").ok();
    env::remove_var("PSMUX_TARGET_FULL");
    let mut out = Vec::new();
    for name in crate::session::list_session_names_ns(ns) {
        env::set_var("PSMUX_TARGET_SESSION", &name);
        if let Ok(text) = send_control_with_response(line.to_string()) {
            out.push((name, text));
        }
    }
    match saved_session {
        Some(v) => env::set_var("PSMUX_TARGET_SESSION", v),
        None => env::remove_var("PSMUX_TARGET_SESSION"),
    }
    if let Some(v) = saved_full { env::set_var("PSMUX_TARGET_FULL", v); }
    out
}

/// The tty a client `-t` names, if it names a client: a tty path as given, or
/// `%N` for `/dev/pts/N`. Anything else is not a client spec.
fn client_target_tty(target: &str) -> Option<String> {
    match target.strip_prefix('%') {
        Some(n) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => Some(format!("/dev/pts/{}", n)),
        _ if target.starts_with('/') => Some(target.to_string()),
        _ => None,
    }
}

/// The session (port file base name) whose server has the client `spec`
/// attached, by name or tty as tmux's cmd_find_client accepts them.
fn session_holding_client(ns: Option<&str>, spec: &str) -> Option<String> {
    let line = format!("list-clients -F {}\n", crate::util::quote_arg("#{client_name}"));
    query_every_session(ns, &line)
        .into_iter()
        .find(|(_, text)| text.lines().any(|tty| crate::cli::client_spec_matches(tty.trim(), spec)))
        .map(|(name, _)| name)
}

/// The most recently active client of the namespace's sessions, by name
/// (tmux's cmd_find_best_client), or None with no client attached anywhere.
fn best_client_name(ns: Option<&str>) -> Option<String> {
    let line = format!("list-clients -F {}\n", crate::util::quote_arg("#{client_activity} #{client_name}"));
    query_every_session(ns, &line)
        .into_iter()
        .flat_map(|(_, text)| {
            text.lines()
                .filter_map(|l| {
                    let (a, n) = l.trim().split_once(' ')?;
                    Some((a.parse::<u64>().ok()?, n.to_string()))
                })
                .collect::<Vec<_>>()
        })
        .max_by_key(|(a, _)| *a)
        .map(|(_, n)| n)
}

/// The session whose server has the client a `switch-client` acts on, or
/// `None` to keep the routing already chosen. tmux finds that client before
/// anything else (cmd-queue.c, CMD_CLIENT_CFLAG at tag 3.8): `-c` names it,
/// inside a pane it is the pane's own client, and otherwise it is the most
/// recently active client (cmd_find_best_client). psmux has a server per
/// session, so that client may be on any of them. With no client anywhere the
/// routing stays as it was. A `-c` that names no client is tmux's
/// `can't find client`. Shared server mode has one server for every session,
/// so routing there is left alone.
fn switch_client_route(ns: Option<&str>, client: Option<&str>) -> Option<String> {
    if crate::server::shared::resolve_for_this_process() == Ok(crate::server::shared::ServerMode::Shared) {
        return shared_switch_client_route(ns, client);
    }
    if let Some(c) = client {
        let wanted = client_target_tty(c).unwrap_or_else(|| c.to_string());
        return match session_holding_client(ns, &wanted) {
            Some(sess) => Some(sess),
            None => {
                eprintln!("psmux: can't find client: {}", c);
                std::process::exit(1);
            }
        };
    }
    let tmux_env = env::var("TMUX").ok();
    let psmux_dir = std::path::PathBuf::from(crate::paths::psmux_dir());
    if crate::session::pane_session_in_namespace(ns, tmux_env.as_deref(), &psmux_dir).is_some() {
        return None;
    }
    let line = format!("list-clients -F {}\n", crate::util::quote_arg("#{client_activity}"));
    let listings = query_every_session(ns, &line);
    let routed = env::var("PSMUX_TARGET_SESSION").ok();
    crate::cli::best_client_session(&listings, routed.as_deref())
}

/// `switch_client_route` on a shared server (#798, r27). Every session of the
/// namespace is on one server and each answers a bare `list-clients` with
/// every client of it, so the session holding the client is the one whose
/// name is the client's `client_session`. The line goes to that session,
/// whose switch-client acts on its own client: `-c` names the client, and
/// outside a pane it is the most recently active client of the server
/// (tmux's cmd_find_best_client). It was left in the session the CLI routed
/// to, so `switch-client -c X` moved another session's client.
fn shared_switch_client_route(ns: Option<&str>, client: Option<&str>) -> Option<String> {
    let wanted = match client {
        Some(c) => client_target_tty(c).unwrap_or_else(|| c.to_string()),
        None => {
            let tmux_env = env::var("TMUX").ok();
            let psmux_dir = std::path::PathBuf::from(crate::paths::psmux_dir());
            if crate::session::pane_session_in_namespace(ns, tmux_env.as_deref(), &psmux_dir).is_some() {
                return None;
            }
            best_client_name(ns)?
        }
    };
    let line = format!("list-clients -F {}\n", crate::util::quote_arg("#{client_name} #{client_session}"));
    let prefix = ns.map(|n| format!("{n}__"));
    let holder = query_every_session(ns, &line).into_iter().find(|(base, text)| {
        let name = match &prefix {
            Some(p) => base.strip_prefix(p.as_str()).unwrap_or(base),
            None => base.as_str(),
        };
        text.lines().any(|l| {
            l.trim_end()
                .split_once(" ")
                .is_some_and(|(tty, sess)| sess == name && crate::cli::client_spec_matches(tty.trim(), &wanted))
        })
    });
    match (holder, client) {
        (Some((base, _)), _) => Some(base),
        (None, Some(c)) => {
            eprintln!("psmux: can't find client: {}", c);
            std::process::exit(1);
        }
        (None, None) => None,
    }
}

/// A CLI command list (see [`crate::cli::split_cli_command_list`]): `args`
/// cut to its first command, and the one line the whole list goes to the
/// server as. `None` dispatches `args` whole, as before. Control mode reads
/// its commands from stdin and keeps its argv.
fn split_command_list_args(args: &[String]) -> Option<(Vec<String>, CommandList)> {
    let index = process_command_index(args)?;
    if args[1..index].iter().any(|a| a == "-C" || a == "-CC") {
        return None;
    }
    let (first, queued) = crate::cli::split_cli_command_list(&args[index..])?;
    let mut cut = args[..index].to_vec();
    cut.extend(first.iter().cloned());
    let mut commands = vec![first];
    commands.extend(queued);
    Some((
        cut,
        CommandList {
            commands,
            globals: args[1..index].to_vec(),
            target_session: env::var_os("PSMUX_TARGET_SESSION"),
            target_full: env::var_os("PSMUX_TARGET_FULL"),
        },
    ))
}

/// A CLI command list, every command (the first included), with what running
/// one of them as its own invocation needs: the global flags (`-L ns`, ...)
/// and the routing variables as this process found them, before the first
/// command's routing rewrote them.
struct CommandList {
    commands: Vec<Vec<String>>,
    globals: Vec<String>,
    target_session: Option<std::ffi::OsString>,
    target_full: Option<std::ffi::OsString>,
}

/// Run `commands` of a list after the session `routed_base` was chosen for
/// them: the leading run that stays on that session goes down ONE connection
/// as one line (the server's connection loop runs them in order and stops at
/// the first that fails), and every command from the first that leaves it
/// ([`crate::cli::command_list_shares_session`]) runs as its own invocation
/// of this binary, with its own routing and client side arm, as the CLI runs
/// it alone. `first_is_routed`: `commands[0]` is the command this process
/// already routed to `routed_base`. What the commands print goes to stdout,
/// their errors to stderr. Returns the exit status: 0, or that of the first
/// command that failed, after which nothing else runs (tmux cmd-queue.c).
fn run_command_list_on(
    list: &CommandList,
    commands: &[Vec<String>],
    routed_base: &str,
    first_is_routed: bool,
    ns: Option<&str>,
) -> i32 {
    let mut shared = usize::from(first_is_routed && !commands.is_empty());
    while shared < commands.len()
        && crate::cli::command_list_shares_session(&commands[shared], ns, routed_base)
    {
        shared += 1;
    }
    if shared > 0 {
        // Spawning commands of the list give their panes this client's PATH
        // (#829), as each would run alone.
        let path = env::var_os("PATH");
        let with_path: Vec<Vec<String>> = commands[..shared]
            .iter()
            .map(|c| crate::cli::with_client_path(c, path.as_deref()))
            .collect();
        let line = crate::cli::command_list_wire_line(&with_path[0], &with_path[1..]);
        // A list holding a `wait-for` that blocks waits as long as it does.
        let waits = commands[..shared].iter().any(|c| {
            matches!(c.first().map(String::as_str), Some("wait-for" | "wait"))
                && !c.iter().any(|a| a == "-S" || a == "-U")
        });
        let reply = match if waits {
            crate::session::send_control_with_response_wait(format!("{}\n", line))
        } else {
            send_control_with_response(format!("{}\n", line))
        } {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("psmux: {}", e);
                return 1;
            }
        };
        let (out, errors) = crate::cli::command_list_reply(&reply);
        let _ = io::stdout().write_all(out.as_bytes());
        let _ = io::stdout().flush();
        if !errors.is_empty() {
            for error in errors {
                eprintln!("psmux: {}", error);
            }
            return 1;
        }
    }
    for command in &commands[shared..] {
        let status = run_list_command_alone(list, command);
        if status != 0 {
            return status;
        }
    }
    0
}

/// The commands after a `new-session` in a CLI command list, run on the
/// session it created (or, with `-A`, found): `session_base` is its registry
/// base. A `-t` new-session's group target is not their default target.
/// Returns the exit status (0 when there is no list).
fn run_new_session_list(list: Option<&CommandList>, session_base: &str, ns: Option<&str>) -> i32 {
    let Some(list) = list else { return 0 };
    env::set_var("PSMUX_TARGET_SESSION", session_base);
    env::remove_var("PSMUX_TARGET_FULL");
    run_command_list_on(list, &list.commands[1..], session_base, false, ns)
}

/// One command of a list as its own invocation of this binary: the same
/// global flags, the routing variables this process started with, and the
/// terminal's stdio, so it behaves exactly as `psmux <command>` would.
fn run_list_command_alone(list: &CommandList, command: &[String]) -> i32 {
    let exe = env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("psmux"));
    let mut child = std::process::Command::new(exe);
    child.args(&list.globals).args(command);
    for (key, value) in [
        ("PSMUX_TARGET_SESSION", &list.target_session),
        ("PSMUX_TARGET_FULL", &list.target_full),
    ] {
        match value {
            Some(v) => { child.env(key, v); }
            None => { child.env_remove(key); }
        }
    }
    let _ = io::stdout().flush();
    match child.status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(e) => {
            eprintln!("psmux: {}", e);
            1
        }
    }
}

/// `psmux <alias> ...` for a `command-alias`. The client keeps no alias table,
/// so it asks the server, as tmux's client leaves a name it cannot parse to
/// the server's parser. The alias's commands go through [`run_main_with`]
/// again, in this process, with the same global flags, so each takes its own
/// client side arm (`display -p`, `attach`, a command list) without paying
/// for a second process start. That run is marked expanded, so a name still
/// unknown there is not looked up again (tmux expands an alias once).
/// None when `args[index]` is no alias. When no server answers the lookup
/// the error is returned, as tmux's client reports "no server running" for
/// a name it could not parse (client.c).
/// `fallback`: the word is also a tmux command (a prefix or an alias), which
/// runs when no server answers the alias query, so that failure is not the
/// answer (`new-s` with no server running makes the session).
fn run_cli_alias(args: &[String], index: usize, fallback: bool) -> Option<io::Result<()>> {
    // The table is the server's, not the command's target's: the -t is for
    // the alias's command to resolve in the run below. Scoped to it, a pane
    // the routed session does not hold made the query fail and the alias an
    // unknown command; a session that does not exist leaves the routing too.
    let saved_full = env::var("PSMUX_TARGET_FULL").ok();
    env::remove_var("PSMUX_TARGET_FULL");
    let query = || send_control_with_response("show-options -s command-alias\n".to_string());
    // When neither answers, the routed attempt's error is the one to show:
    // it names the namespace and session the command was aimed at.
    let reply = query().or_else(|first| {
        let saved_session = env::var("PSMUX_TARGET_SESSION").ok();
        env::remove_var("PSMUX_TARGET_SESSION");
        let reply = query();
        if let Some(v) = saved_session { env::set_var("PSMUX_TARGET_SESSION", v); }
        reply.map_err(|_| first)
    });
    if let Some(v) = saved_full { env::set_var("PSMUX_TARGET_FULL", v); }
    let reply = match reply {
        Ok(reply) => reply,
        Err(_) if fallback => return None,
        Err(e) => return Some(Err(e)),
    };
    let commands = crate::command_alias::from_show_output(&reply).expand(&args[index..])?;
    let mut argv: Vec<String> = Vec::new();
    for words in &commands {
        if !argv.is_empty() {
            argv.push(";".to_string());
        }
        argv.extend(words.iter().cloned());
    }
    if argv.is_empty() {
        return Some(Ok(()));
    }
    let mut full: Vec<String> = args[..index].to_vec();
    full.extend(argv);
    Some(run_main_with(full, true))
}

fn main() {
    crate::startup_trace::mark("cli.entry");
    if let Err(e) = run_main() {
        // Print a user-friendly error message instead of Rust's Debug format
        // which shows "Error: Custom { kind: Other, error: \"...\" }"  (fixes #47)
        let mut msg = e.to_string();
        // Under `-S` the routing base is an internal `sock-<hash>__<session>`
        // name; say which socket had no server, as tmux does (#730).
        if let Some(path) = crate::socket_path::cli_socket_path() {
            if msg.starts_with("no server running on session '") {
                msg = format!("no server running on {}", path);
            }
        }
        eprintln!("psmux: {}", msg);
        std::process::exit(1);
    }
}

/// The session a `-t` names by name (`NAME`, `=NAME`, `NAME:...`), for the
/// "no such session" / "can't find session" report when no server runs for
/// it. None for an id (`%N`, `@N`, `$N`), a `window.pane` form, or no -t.
pub(crate) fn named_target_session(target: Option<&str>) -> Option<String> {
    let t = crate::cli::strip_exact_match_prefix(target?.trim());
    if t.is_empty() || t.starts_with(['%', '@', '$']) {
        return None;
    }
    let session = match t.find(':') {
        Some(colon) => &t[..colon],
        None if t.contains('.') => return None,
        None => t,
    };
    let session = crate::cli::strip_exact_match_prefix(session);
    (!session.is_empty()).then(|| session.to_string())
}

/// tmux's message for a `-t` naming no session, for the CLI commands that
/// read it as a session: cmd-find.c's "can't find session" for list-windows,
/// and the environment and option commands' "no such session".
pub(crate) fn missing_session_cli_wording(cmd: &str) -> Option<&'static str> {
    match cmd {
        "list-windows" | "lsw" => Some("can't find session"),
        "set-environment" | "setenv" | "show-environment" | "showenv"
        | "show-options" | "show" | "show-option" => Some("no such session"),
        _ => None,
    }
}

/// Whether the command line is `show-options -q`, which says nothing about a
/// target that names nothing.
fn quiet_show_options(args: &[String], command_index: Option<usize>) -> bool {
    command_index.is_some_and(|index| {
        // Up to the `;` of a command list.
        let words: Vec<&str> =
            args[index + 1..].iter().map(String::as_str).take_while(|word| *word != ";").collect();
        crate::server::show_format::is_quiet(&args[index], &words)
    })
}

fn process_command_index(args: &[String]) -> Option<usize> {
    let mut i = 1;
    while i < args.len() {
        if matches!(args[i].as_str(), "-t" | "-L" | "-f" | "-S" | "-T") && i + 1 < args.len() {
            i += 2;
        } else if matches!(args[i].as_str(), "-h" | "--help" | "-V" | "-v" | "--version") {
            return Some(i);
        } else if args[i].starts_with('-') {
            i += 1;
        } else {
            return Some(i);
        }
    }
    None
}

fn process_target_position(args: &[String], command_index: usize) -> Option<usize> {
    if let Some(position) = args[1..command_index].iter().position(|arg| arg == "-t") {
        return Some(position + 1);
    }

    let command = &args[command_index];
    // new-session's own -t names the session to group with
    // (cmd-new-session.c:142-160), which need not exist, not where to send
    // the command. Taken as the routing target, it was also cut from the
    // line, so the new session never joined a group.
    if matches!(command.as_str(), "new-session" | "new") {
        return None;
    }
    let command_args = &args[command_index + 1..];
    let scan_end = crate::cli::outer_target_scan_end(command, command_args);
    command_args[..scan_end]
        .iter()
        .position(|arg| arg == "-t")
        .map(|position| command_index + 1 + position)
}

#[cfg(test)]
mod process_command_arg_tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_string()).collect()
    }

    #[test]
    fn child_target_after_separator_does_not_route_client() {
        let args = strings(&[
            "psmux",
            "new-window",
            "-t",
            "outer",
            "--",
            "program",
            "-t",
            "child",
        ]);
        let command = process_command_index(&args).unwrap();
        assert_eq!(process_target_position(&args, command), Some(2));
    }

    #[test]
    fn new_session_own_target_is_the_group_not_the_route() {
        // `new-session -t a` groups with a (cmd-new-session.c:142-160): it
        // must not route the client, so it is not cut from the line either.
        for command in ["new-session", "new"] {
            let args = strings(&["psmux", "-L", "grp", command, "-d", "-s", "b", "-t", "a"]);
            let index = process_command_index(&args).unwrap();
            assert_eq!(process_target_position(&args, index), None, "{command}");
        }
    }

    #[test]
    fn a_target_before_new_session_still_routes() {
        let args = strings(&["psmux", "-t", "outer", "new-session", "-d", "-s", "b"]);
        let index = process_command_index(&args).unwrap();
        assert_eq!(process_target_position(&args, index), Some(1));
    }

    #[test]
    fn other_commands_keep_their_own_target_route() {
        let args = strings(&["psmux", "new-window", "-d", "-t", "a"]);
        let index = process_command_index(&args).unwrap();
        assert_eq!(process_target_position(&args, index), Some(3));
    }

    #[test]
    fn deferred_target_does_not_route_client() {
        let args = strings(&["psmux", "bind-key", "x", "kill-window", "-t", "child"]);
        let command = process_command_index(&args).unwrap();
        assert_eq!(process_target_position(&args, command), None);
    }

    #[test]
    fn global_target_before_command_routes_client() {
        let args = strings(&["psmux", "-t", "outer", "new-window"]);
        let command = process_command_index(&args).unwrap();
        assert_eq!(process_target_position(&args, command), Some(1));
    }
}

/// Global (pre-subcommand) options that take a value, mirroring the value
/// letters psmux's own global scanner consumes (`-L`, `-f`, `-S`, `-T`, `-t`).
/// tmux's own program options go through getopt(3), which reports
/// `option requires an argument -- L`; psmux uses the same wording as the
/// per-command check so there is exactly one message for this class of error.
const GLOBAL_VALUE_FLAGS: &[&str] = &["-t", "-L", "-f", "-S", "-T"];

/// Issue #635: reject `psmux [globals] <command> ... -X` where `-X` is a
/// value-taking flag with nothing after it, before ANY side effect. Exits the
/// process on failure, like tmux, which never runs the command.
fn validate_dangling_flag_values(args: &[String]) {
    // Global region first, in parse order.
    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        if GLOBAL_VALUE_FLAGS.contains(&arg) {
            if i + 1 >= args.len() {
                eprintln!("ERROR: {} expects an argument", arg);
                std::process::exit(1);
            }
            i += 2;
        } else if arg.starts_with('-') && arg != "-" {
            i += 1;
        } else {
            break; // the subcommand
        }
    }
    // Then the command's own flags, against the tmux template table.
    if let Some(index) = process_command_index(args) {
        let tail: Vec<&str> = args[index + 1..].iter().map(String::as_str).collect();
        if let Err(e) = crate::cli::validate_flag_arguments(&args[index], &tail) {
            eprintln!("ERROR: {}", e);
            std::process::exit(1);
        }
    }
}

/// Print the config warnings the server recorded, once it has got far enough to
/// have written them down.
///
/// The server writes `config-warnings.log` only after it has loaded the config,
/// and the config load is the last thing it does: the listener, the accept
/// thread and the port file all come first so a `run-shell` inside the config
/// can connect back to the server that is running it. A detached start waits
/// for `list-windows`, which only the main loop answers, so by then the log is
/// there. Every attached start stops as soon as the port is reachable, which
/// the server offers before it has read a line of config, so the read used to
/// come first and find nothing (#706). Take the same round trip rather than
/// make the gates stricter: the attach that follows has to wait for the main
/// loop in any case, and five starts to a drawn status bar averaged 420ms
/// before this round trip and 406ms after it.
///
/// Call it only where a server was actually started or claimed. Attaching to a
/// server that is already running reloads no config, so there is nothing new to
/// report and the previous run's log is not this client's to print.
///
/// The round trip itself carries the warnings, asked of the server this client
/// started, rather than reading them back from `config-warnings.log`. That file
/// is one name for every server sharing the data directory, so another server
/// loading or sourcing a config at the same moment could overwrite it between
/// this server's write and this client's read, and the client printed the
/// other server's warnings or lost its own (#706, second symptom). The log is
/// only read when the server does not understand the request, which is a
/// server built before it existed.
fn surface_config_warnings(since_epoch: u64, detached: bool) {
    let reply = send_control_with_response("__config-warnings\n".to_string()).ok();
    let (cfg_warnings, source) = match reply.as_deref().and_then(crate::server::parse_config_warnings_reply) {
        Some(w) => (w, "server"),
        None => (crate::server::read_fresh_config_warnings(since_epoch), "log"),
    };
    crate::startup_trace::mark_detail("cli.cfgwarn",
        &format!("found={} since={} detached={} from={}", cfg_warnings.len(), since_epoch, detached, source));
    if cfg_warnings.is_empty() {
        return;
    }
    eprintln!("psmux: {} config warning(s):", cfg_warnings.len());
    for w in &cfg_warnings {
        eprintln!("psmux:   {}", w);
    }
}
/// Send `claim-prepare` to the standby `warm_base` (#1147): it adopts this
/// process's environment and loads the config now, before a `start-server`
/// command list runs on it, as tmux's server does when it starts. Best
/// effort: a standby that does not answer is claimed as before.
fn prepare_standby_for_list(warm_base: &str) {
    let Some(port) = std::fs::read_to_string(crate::paths::port_file(warm_base))
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
    else {
        return;
    };
    let Some(key) = crate::session::read_session_key(warm_base).ok().filter(|k| !k.is_empty()) else {
        return;
    };
    let line = format!("claim-prepare -E {}\n", crate::client_env::own_environment_hex());
    let _ = crate::session::send_auth_cmd_response(&format!("127.0.0.1:{}", port), &key, line.as_bytes());
}
/// Make sure namespace `ns` has its `__warm__` standby (`warm_base`) running,
/// spawning one if not. With `wait`, return only once it answers commands,
/// because `start-server` is about to hand it its queued commands (#734).
fn ensure_standby_server(ns: Option<&str>, warm_base: &str, wait: bool) -> io::Result<()> {
    let warm_port_path = crate::paths::port_file(warm_base);
    let answering = || -> bool {
        let Some(port) = std::fs::read_to_string(&warm_port_path)
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
        else {
            return false;
        };
        let Some(key) = crate::session::read_session_key(warm_base).ok().filter(|k| !k.is_empty()) else {
            return false;
        };
        let addr = format!("127.0.0.1:{}", port);
        matches!(
            crate::session::send_auth_cmd_response(&addr, &key, b"display-message -p '#{pid}'\n"),
            Ok(ref r) if r.trim().parse::<u32>().is_ok()
        )
    };
    let reachable = std::fs::read_to_string(&warm_port_path)
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .map(|port| {
            std::net::TcpStream::connect_timeout(
                &format!("127.0.0.1:{}", port).parse().unwrap(),
                Duration::from_millis(100),
            )
            .is_ok()
        })
        .unwrap_or(false);
    // One left by another build (#1211) is replaced, not adopted.
    let reachable = reachable && {
        let ours = crate::session::standby_build_matches(warm_base);
        if !ours {
            if let (Ok(port), Ok(key)) = (std::fs::read_to_string(&warm_port_path), crate::session::read_session_key(warm_base)) {
                crate::session::retire_standby(&format!("127.0.0.1:{}", port.trim()), &key);
            }
        }
        ours
    };
    let mut spawned_pid: Option<u32> = None;
    if !reachable {
        // Clean up a stale port file if any, then spawn the standby.
        let _ = std::fs::remove_file(&warm_port_path);
        let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("psmux"));
        let mut server_args: Vec<String> = vec!["server".into(), "-s".into(), "__warm__".into()];
        if let Some(l) = ns {
            server_args.push("-L".into());
            server_args.push(crate::session::namespace_label(l));
        }
        // Detect terminal size for the warm server
        if let Ok((tw, th)) = crossterm::terminal::size() {
            let h = th.saturating_sub(1);
            if tw > 0 && h > 0 {
                server_args.push("-x".into());
                server_args.push(tw.to_string());
                server_args.push("-y".into());
                server_args.push(h.to_string());
            }
        }
        #[cfg(windows)]
        {
            spawned_pid = Some(crate::platform::spawn_server_hidden(&exe, &server_args)?);
        }
        #[cfg(not(windows))]
        {
            let mut cmd = std::process::Command::new(&exe);
            for a in &server_args { cmd.arg(a); }
            cmd.stdin(std::process::Stdio::null());
            cmd.stdout(std::process::Stdio::null());
            cmd.stderr(std::process::Stdio::null());
            let child = cmd.spawn().map_err(|e| io::Error::new(io::ErrorKind::Other, format!("failed to spawn warm server: {e}")))?;
            spawned_pid = Some(child.id());
        }
    }
    if !wait {
        return Ok(());
    }
    // Same bound as new-session's readiness wait: a healthy server answers in
    // well under a second, and a dead one is caught by the pid check.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        if answering() {
            return Ok(());
        }
        if let Some(pid) = spawned_pid {
            if !crate::platform::process_is_alive(pid) {
                break;
            }
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    eprintln!("psmux: server failed to start");
    std::process::exit(1);
}

/// Whether a std handle (-10 stdin, -11 stdout, -12 stderr) is a real Windows
/// console. Unlike `is_terminal()`, an MSYS2 or Cygwin pty pipe is not one.
#[cfg(windows)]
fn std_handle_is_console(id: i32) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(n: u32) -> *mut std::ffi::c_void;
        fn GetConsoleMode(h: *mut std::ffi::c_void, m: *mut u32) -> i32;
    }
    let mut mode = 0u32;
    unsafe { GetConsoleMode(GetStdHandle(id as u32), &mut mode) != 0 }
}

/// The CLI's run-shell as psmux ran it before the native reply, for when no
/// server is reachable or it is from an older psmux (nothing has been sent to
/// it). A plain foreground command runs here and takes its exit code; a
/// command with a format, or any `-b`, goes to the server as the legacy line;
/// with no server those run here too, the format text unexpanded.
fn run_shell_legacy_cli(parsed: &crate::commands::RunShellArgs, shell_cmd_str: &str) -> io::Result<()> {
    let background = parsed.background;
    let delay = parsed.delay;
    if shell_cmd_str.trim().is_empty() {
        // `-d` with no command only waits (cmd-run-shell.c:125).
        if let Some(delay) = delay {
            if !background {
                std::thread::sleep(delay);
            }
        }
        return Ok(());
    }
    if crate::commands::cli_run_shell_goes_to_server(shell_cmd_str, background) {
        let line = crate::commands::cli_run_shell_legacy_line(
            background, delay, parsed.cwd.as_deref(), shell_cmd_str);
        match crate::session::send_control_with_response_wait(line) {
            Ok(resp) => {
                if !resp.is_empty() {
                    io::stdout().write_all(resp.as_bytes())?;
                }
                return Ok(());
            }
            Err(e) => {
                eprintln!("run-shell: {} (running without format expansion)", e);
            }
        }
    }
    let shell_cmd = crate::util::expand_run_shell_path(shell_cmd_str);
    let job_env = crate::commands::fetch_server_job_environment();
    let cwd = crate::commands::resolve_run_shell_cwd(parsed.cwd.as_deref());
    let build = |cmd: &str| {
        let mut c = crate::commands::build_run_shell_command(cmd, cwd.as_deref());
        if let Some(env) = &job_env {
            crate::commands::apply_server_job_environment(&mut c, env);
        }
        c
    };
    if let Some(delay) = delay {
        std::thread::sleep(delay);
    }
    if background {
        let mut c = build(&shell_cmd);
        crate::commands::null_job_output(&mut c);
        if let Err(e) = c.spawn() {
            eprintln!("run-shell: {}: {}", shell_cmd, e);
            std::process::exit(1);
        }
        Ok(())
    } else {
        let output = build(&shell_cmd).output()?;
        write_shell_output(io::stdout(), -11, &output.stdout)?;
        write_shell_output(io::stderr(), -12, &output.stderr)?;
        std::process::exit(output.status.code().unwrap_or(0));
    }
}

fn write_shell_output(mut stream: impl Write, _std_handle: i32, bytes: &[u8]) -> io::Result<()> {
    // Windows console stdio requires UTF-8. Redirected output, an MSYS2 pty
    // pipe included, retains the child's bytes.
    #[cfg(windows)]
    if std_handle_is_console(_std_handle) {
        return stream.write_all(String::from_utf8_lossy(bytes).as_bytes());
    }
    stream.write_all(bytes)
}

fn run_main() -> io::Result<()> {
    run_main_with(env::args().collect(), false)
}

/// One CLI run over `argv` (program name first). `alias_expanded` is set on
/// the run that carries a `command-alias`'s commands (run_cli_alias).
fn run_main_with(argv: Vec<String>, alias_expanded: bool) -> io::Result<()> {
    // Kept for the run again under a command's full name (the fallback arm:
    // a tmux alias no arm takes, or a unique prefix, once no command-alias
    // of the server's claimed the word).
    let original_argv = argv.clone();
    // `-L=foo` first (flag_equals), then `-Lfoo` (attached globals), then
    // command-level `-tname` (attached target): running attached passes
    // first would mis-split `-L=foo` into `-L` + `=foo`.
    let args: Vec<String> = crate::cli::normalize_attached_target_flag(
        crate::cli::normalize_attached_global_args(
            crate::cli::normalize_flag_equals(argv),
        ),
    );
    // `psmux a \; b`: from here on `args` is the first command alone, which
    // decides routing and the client side target check; the whole list goes
    // to the server as one line just before dispatch (run_command_list).
    let (mut args, command_list) = match split_command_list_args(&args) {
        Some((first, list)) => (first, Some(list)),
        None => (args, None),
    };
    // `-t s:1.` is `-t s:1` (tmux reads an empty pane part as none), for the
    // command's own targets and a global `-t` before it, so routing, the
    // target checks below and the line sent to the server all see one form.
    // A list's later commands are canonicalized by the server.
    if let Some(index) = process_command_index(&args) {
        // A command whose arm reads flags as exact tokens gets its clusters
        // split first, so `new-window -dt :1` and `kill-window -at :1` reach
        // routing, the arm and the server as `-d -t :1` and `-a -t :1` (#938).
        if let Some(split) = crate::cli::split_command_flag_clusters(&args[index], &args[index + 1..]) {
            args.truncate(index + 1);
            args.extend(split);
        }
        crate::cli::canonicalize_target_values(&mut args[index..]);
        let mut i = 1;
        while i + 1 < index {
            if args[i] == "-t" {
                if let Some(v) = crate::cli::drop_empty_pane_part(&args[i + 1]) {
                    args[i + 1] = v;
                }
            }
            i += if matches!(args[i].as_str(), "-t" | "-L" | "-f" | "-S" | "-T") { 2 } else { 1 };
        }
    }
    // A list led by a command that runs alone (`ls \; ...`, `run-shell ...
    // \; ...`) runs command by command, each its own invocation, before this
    // process routes anything. new-session runs its own arm and then the rest
    // on the session it made (see the new-session arm).
    if let Some(list) = &command_list {
        let first = list.commands[0][0].as_str();
        if crate::cli::command_list_runs_alone(first) && !matches!(first, "new-session" | "new") {
            for command in &list.commands {
                let status = run_list_command_alone(list, command);
                if status != 0 {
                    std::process::exit(status);
                }
            }
            return Ok(());
        }
    }

    // Issue #635: a value-taking flag with NO value must be rejected before
    // anything else happens, exactly as tmux's arguments.c does. This must be
    // the FIRST thing after normalization: `kill-window -t` killed the current
    // window and `kill-session -t` destroyed the current session (the fallback
    // reads the inherited PSMUX_TARGET_SESSION), both silently at exit 0.
    validate_dangling_flag_values(&args);

    // Set console code page to UTF-8 early so ALL output paths (CLI commands
    // like capture-pane, list-sessions, display-message, etc.) correctly
    // render multi-byte Unicode characters instead of mojibake.
    enable_virtual_terminal_processing();

    // Clean up any stale port files at startup. Both sweeps below share one
    // process table, walked only if a registry needs it (#650 fallback).
    let startup_pin = crate::platform::process_info::pin_on_first_walk();
    cleanup_stale_port_files();
    // Then drop registry files whose `.port` entry is already gone (issue
    // #530). The sweep above is the only thing that can reach them, and it
    // finds entries BY their `.port` file — so a satellite that outlives its
    // port is invisible to it and accumulates forever.
    crate::session::prune_orphaned_registry_files();
    drop(startup_pin);
    // Then reap any LIVE but orphaned server processes (issue #448): duplicates
    // or crashed-client headless servers that cleanup_stale_port_files cannot
    // see because they have no registry file. Bounds the process count so
    // orphans can't accumulate to the point of exhausting Windows desktop-heap.
    reap_orphaned_servers();

    // Parse -L flag early (tmux-compatible: names the server socket for namespace isolation)
    // In psmux, -L <name> creates a namespace prefix for session port/key files.
    // Sessions under -L "foo" are stored as "foo__sessionname.port".
    // IMPORTANT: Only recognize -L as a global flag when it appears BEFORE the subcommand.
    // This avoids conflict with subcommand flags (e.g. select-pane -L, resize-pane -L).
    let mut l_socket_name: Option<String> = None;
    let mut s_socket_path: Option<String> = None;
    let mut f_config_file: Option<String> = None;
    let mut precommand_target: Option<String> = None;
    let mut control_mode: u8 = 0; // 0=off, 1=-C (echo), 2=-CC (no echo)
    // `-f scrollback` on attach-session or new-session (crate::scrollback).
    let mut scrollback: Option<crate::cli::ClientFlags> = None;
    // `-T features`, as many times as it is given (tmux.c:476 at tag 3.8).
    let mut client_flag_features = crate::terminal_features::TerminalFeatures::from_bits(0);
    {
        let mut i = 1; // skip binary name
        while i < args.len() {
            let arg = &args[i];
            if arg == "-CC" {
                control_mode = 2;
                i += 1;
            } else if arg == "-C" {
                control_mode = 1;
                i += 1;
            } else if arg == "-L" && i + 1 < args.len() {
                l_socket_name = Some(args[i + 1].clone());
                i += 2;
            } else if arg == "-f" && i + 1 < args.len() {
                f_config_file = Some(args[i + 1].clone());
                i += 2;
            } else if arg == "-t" && i + 1 < args.len() {
                precommand_target = Some(args[i + 1].clone());
                i += 2;
            } else if arg == "-S" && i + 1 < args.len() {
                s_socket_path = Some(args[i + 1].clone());
                i += 2;
            } else if arg == "-T" && i + 1 < args.len() {
                client_flag_features = client_flag_features.with_client_flag(&args[i + 1]);
                i += 2;
            } else if arg.starts_with('-') {
                i += 1; // skip single global flags (e.g. -v, -V)
            } else {
                break; // hit the subcommand name — stop scanning for global flags
            }
        }
    }

    // Issue #1080: what `-T` says the outer terminal does is this client's
    // to report when it attaches. The value used to be read as the command.
    crate::terminal_features::set_client_flag_features(client_flag_features);

    // A `-L` name starts the file name of every registry entry it holds, so a
    // character Windows cannot keep in a file name (`-L x:y`) wrote the
    // entries where nothing finds them and orphaned the server. Refuse it
    // before anything is spawned or written.
    if let Some(msg) = l_socket_name.as_deref().and_then(crate::session::invalid_socket_name_error) {
        eprintln!("psmux: {}", msg);
        std::process::exit(1);
    }
    // From here on the namespace is its registry key, which is the name itself
    // unless the name has `__` in it or ends with `_` (discussion #844).
    let mut l_socket_name = l_socket_name.as_deref().map(crate::session::namespace_key);

    // Issue #730: `-S <path>` names a server just as `-L` does, and wins over
    // `-L` like tmux (tmux.c main: a path, when given, is used as is and the
    // label is never expanded). It used to be skipped here, so every `-S`
    // command reached the DEFAULT server, `kill-server` included. The path is
    // exported for the server this client may spawn, which reports it as
    // `#{socket_path}`. The variable is not cleared when `-S` is absent: the
    // `server` invocation a client spawns carries only `-L <ns>` and reads it
    // from here, and a server trusts it only when it hashes to its own
    // namespace, so a copy inherited from anywhere else is inert.
    if let Some(path) = s_socket_path.as_deref() {
        match crate::socket_path::namespace_for_socket_path(path, &crate::paths::psmux_dir()) {
            Ok(ns) => l_socket_name = ns,
            Err(e) => {
                eprintln!("psmux: {}", e);
                std::process::exit(1);
            }
        }
        env::set_var(crate::socket_path::SOCKET_PATH_ENV, path);
        crate::socket_path::set_cli_socket_path(path);
    }
    // Neither -L nor -S: inside a pane, the server is the one `$TMUX` names,
    // as tmux.c main() reads it, so `psmux ls` typed in a pane of `psmux -L
    // work` lists `work`'s sessions. It used to look at the default namespace
    // and say `no server running`, while commands that name a session found
    // the pane's own server through `$TMUX`. Outside a pane, or under a
    // `$TMUX` psmux did not write, nothing changes.
    if l_socket_name.is_none() && s_socket_path.is_none() {
        if let Ok(tmux) = env::var("TMUX") {
            let dir = crate::paths::psmux_dir();
            let live = |ns: &str, port: u16| crate::socket_path::namespace_has_port(&dir, ns, port);
            if let Some(ns) = crate::socket_path::namespace_from_tmux_env(&tmux, &dir, live) {
                if ns.as_deref().is_some_and(crate::socket_path::is_hashed_namespace) {
                    // A `-S` server's pane: its exact path, for a server this
                    // client spawns and for the errors it prints.
                    let path = tmux.split(',').next().unwrap_or_default().to_string();
                    env::set_var(crate::socket_path::SOCKET_PATH_ENV, &path);
                    crate::socket_path::set_cli_socket_path(&path);
                }
                l_socket_name = ns;
            }
        }
    }
    // What `no server running on ...` names: the `-S` path when one was given.
    let shown_socket: Option<String> = s_socket_path.clone();

    // Set PSMUX_CONFIG_FILE if -f was provided, so load_config() picks it up.
    if let Some(ref cf) = f_config_file {
        env::set_var("PSMUX_CONFIG_FILE", cf);
    }

    // Parse -t flag early to set target session for all commands
    // Supports session:window.pane format (e.g., "dev:0.1")
    // PSMUX_TARGET_SESSION stores the port file base name (for port file lookup)
    // PSMUX_TARGET_FULL stores the full target (session:window.pane) for the server
    //
    // Tracks whether THIS command line supplied an explicit `-t <session>`. Only
    // an explicit session target may pin routing; anything else (no -t, a pane/
    // window-only target like `-t %2`, or switch-client) must fall through to the
    // $TMUX-based resolution below so a stale PSMUX_TARGET_SESSION inherited from
    // the pane environment (e.g. a warm-pool shell frozen at `__warm__`) can never
    // hijack the current session. See issue #485.
    let command_index = process_command_index(&args);
    let target_position = command_index.and_then(|index| process_target_position(&args, index));
    // command-prompt's -t names a client (cmd-command-prompt.c:84) and its own
    // arm routes and forwards it, so it stays on the line (#789 follow up).
    // set-buffer's own -t (not one before the command) names a client,
    // CMD_CLIENT_TFLAG|CMD_CLIENT_CANFAIL in cmd-set-buffer.c:40. Its arm
    // sends it on, so the server can refuse one that names another session.
    let set_buffer_own_target = command_index.is_some_and(|index| {
        matches!(args[index].as_str(), "set-buffer" | "setb")
            && target_position.is_some_and(|position| position > index)
    });
    let strip_target_position = command_index
        .filter(|index| !matches!(args[*index].as_str(), "detach-client" | "detach" | "command-prompt"))
        .and(target_position);
    let is_set_option_command = command_index
        .and_then(|index| args.get(index))
        .is_some_and(|command| {
            matches!(
                command.as_str(),
                "set-option" | "set" | "set-window-option" | "setw"
            )
        });
    let set_option_target = if is_set_option_command {
        let index = command_index.expect("set-option command has an index");
        let command_args: Vec<&str> = args[index + 1..]
            .iter()
            .map(String::as_str)
            .collect();
        crate::cli::parse_set_option_args(&command_args)
            .target
            .map(str::to_string)
    } else {
        None
    };
    let explicit_target = if is_set_option_command {
        set_option_target.as_ref().or(precommand_target.as_ref())
    } else {
        target_position.and_then(|position| args.get(position + 1))
    };
    let mut explicit_session_target = false;
    if let Some(target) = explicit_target {
            // move-window/swap-window: a bare -t that names a WINDOW (tmux
            // target-window semantics), not a session. Coerce "N" -> ":N" so the
            // generic parser treats it as a window and routing stays on the current
            // server. Every other command keeps bare = session.
            //
            // The relative and symbolic forms need the same coercion (issue
            // #602): without it `-t -1` was read as the session named "-1" and
            // died in the CLI with "no server running on session '-1'", and
            // `-t {last}` the same way, so neither ever reached the server that
            // knows what they mean. Bare NAMES still mean a session.
            // `select-window` joined them in issue #692: `select-window -t 0`
            // died here with "no server running on session '<ns>__0'" while
            // `-t :0` worked. The command list and the shape test now live in
            // one place, crate::cli::window_target_command.
            let target: String = args
                .iter()
                .find(|a| crate::cli::window_target_command(a))
                .map(|c| crate::cli::coerce_bare_window_target(c, target))
                .unwrap_or_else(|| target.to_string());
            // Extract just the session name for port file lookup
            let parsed_target = crate::cli::parse_target(&target);
            let has_explicit_session = parsed_target.session.is_some();
            let session = parsed_target.session.unwrap_or_else(|| "default".to_string());
            // Store the full target for the server to parse, with $N resolved
            // to the actual session name so the server can look up port files.
            // A lone `$N` of a window or pane command becomes `name:`: bare,
            // the server reads the name as a window of its session first and
            // the on disk name never matches. Session commands take it bare.
            let window_or_pane_command = command_index
                .is_some_and(|i| crate::commands::in_server_target_kind(&args[i]).is_some()
                    || crate::cli::window_target_command(&args[i])
                    || matches!(args[i].as_str(), "unlink-window" | "unlinkw" | "link-window" | "linkw"));
            let resolved_full = if target.starts_with('$') {
                if let Some(colon_pos) = target.find(':') {
                    format!("{}{}", session, &target[colon_pos..])
                } else if window_or_pane_command {
                    format!("{}:", session)
                } else {
                    session.clone()
                }
            } else {
                target.to_string()
            };
            env::set_var("PSMUX_TARGET_FULL", &resolved_full);
            // Apply -L namespace prefix for port file lookup. A `$N` id has
            // already been resolved to the on disk name, which carries the
            // prefix, so do not add it a second time: `-L ns cmd -t $N` used
            // to route to `ns__ns__name`, a server that does not exist.
            let port_file_base = crate::session::namespaced_session_base(l_socket_name.as_deref(), &session);
            // If the -t target includes an explicit session name, use it
            // directly. Otherwise (e.g. -t %2, -t :1.0) fall through to
            // the TMUX env var resolution below so we connect to the right
            // server when invoked from inside a psmux pane.
            //
            // Exception: for switch-client, -t is the DESTINATION session,
            // not the server to route the command to. Skip setting
            // PSMUX_TARGET_SESSION so the TMUX-based fallback below resolves
            // the current (source) session for routing. PSMUX_TARGET_FULL
            // still carries the destination for the server handler.
            let is_switch_client = args.iter().any(|a| a == "switch-client" || a == "switchc");
            // detach-client's -t is a CLIENT spec (tty or %id), not a session to
            // route to. Setting PSMUX_TARGET_SESSION from it made a bare
            // `detach-client -t /dev/pts/3` route as session '/dev/pts/3' and
            // fail with "no session" (issue #565). Route it like switch-client:
            // fall through to -s / $TMUX resolution.
            let is_detach_client = args.iter().any(|a| a == "detach-client" || a == "detach")
                // A command-prompt or show-messages -t that is a client name
                // (a tty, or %N) routes the same way; its arm finds that
                // client's session.
                || (command_index.is_some_and(|i| matches!(args[i].as_str(), "command-prompt" | "show-messages" | "showmsgs"))
                    && client_target_tty(&target).is_some());
            // A bare `-t` of a window or pane command (`rename-window -t w2`,
            // `kill-pane -t 1`) is a window or pane of the current session
            // before it is a session name (cmd-find.c:1093 to :1110). Unless
            // a session of that name exists, it routes like no `-t` at all
            // and the server resolves it; it used to die here with "no server
            // running on session '<ns>__w2'".
            // `0.{previous}` and `w.!` are a window and a special pane of
            // this session too (cmd-find.c:1089), never a session (#1040).
            let bare_window_or_pane = window_or_pane_command
                && (crate::cli::bare_target_token(&target)
                    || (!target.contains(':') && crate::cli::split_special_pane_target(&target).is_some()))
                && !std::path::Path::new(&crate::paths::port_file(&port_file_base)).exists();
            // set-buffer's -t is only used for -w in tmux, and a client that
            // does not exist is not an error. psmux keeps buffers per session,
            // so a -t naming a session still picks that session's buffers;
            // anything else routes like no -t at all instead of ending in
            // "no server running on session '<ns>__<client>'". The -t itself
            // still goes on the line, and that server refuses it if it names
            // another session after all.
            let set_buffer_client = set_buffer_own_target
                && !std::path::Path::new(&crate::paths::port_file(&port_file_base)).exists();
            if set_buffer_client {
                env::remove_var("PSMUX_TARGET_FULL");
            }
            if has_explicit_session && !is_switch_client && !is_detach_client && !bare_window_or_pane && !set_buffer_client {
                // tmux matches a session name exactly and case-sensitively
                // (`session_find` is a strcmp, and the prefix and fnmatch
                // fallbacks of `cmd_find_get_session` are case-sensitive too).
                // The registry lookup opens `<name>.port` on a case-insensitive
                // directory, so `-t =REPRO-CASE` used to land on `repro-case`
                // and even kill it (issue #774). A target whose stored spelling
                // differs is not that session.
                if crate::session::registry_case_variant(&port_file_base).is_some() {
                    eprintln!("psmux: can't find session: {}", session);
                    std::process::exit(1);
                }
                env::set_var("PSMUX_TARGET_SESSION", &port_file_base);
                explicit_session_target = true;
                // tmux's own error for a session command whose -t names no
                // session, at exit 1, instead of "no server running on
                // session '<ns>__NAME'".
                if let Some(wording) = command_index.and_then(|i| missing_session_cli_wording(&args[i])) {
                    if !std::path::Path::new(&crate::paths::port_file(&port_file_base)).exists() {
                        if quiet_show_options(&args, command_index) {
                            std::process::exit(0);
                        }
                        eprintln!("psmux: {}: {}", wording, session);
                        std::process::exit(1);
                    }
                }
            }
    }
    let mut target_from_context = explicit_session_target;
    if !explicit_session_target {
        // No explicit `-t session` on this command line: `$TMUX` (set inside
        // every psmux pane and kept pointing at the live server) is the authority
        // for which server we belong to. It must OVERRIDE any PSMUX_TARGET_SESSION
        // inherited from the pane environment, because a warm-pool shell freezes
        // that variable at `__warm__` (it names the server the pane was born in,
        // not the session it was transplanted into). Guarding on `is_err()` here
        // let that stale value win and routed queries like `display-message -p
        // '#S'` to the wrong session (issue #485).
        let psmux_dir = std::path::PathBuf::from(crate::paths::psmux_dir());
        let tmux_env = env::var("TMUX").ok();
        let pane_session = crate::session::pane_session_in_namespace(
            l_socket_name.as_deref(),
            tmux_env.as_deref(),
            &psmux_dir,
        );
        // #798: a pane of a shared server that moved to another session
        // answers for that session; unchanged for any other pane.
        let pane_session = crate::server::shared::cli_pane_session(l_socket_name.as_deref(), tmux_env.as_deref(), pane_session);
        target_from_context = pane_session.is_some();
        // A command queued after `start-server` (issue #734) carries the
        // standby that start-server brought up, so it reaches that server
        // even before anything has made it the namespace's held one.
        let route_warm = env::var(crate::session::ROUTE_WARM_ENV).ok();
        // ... and when that list goes on to make a session, it reaches that
        // standby before anything else, the calling pane's session or the
        // namespace's latest included: the session is built there (#1147).
        let pinned = crate::session::pinned_standby_route(
            l_socket_name.as_deref(),
            &psmux_dir,
            route_warm.as_deref(),
            env::var_os(crate::session::ROUTE_WARM_PIN_ENV).is_some(),
        );
        if pinned.is_some() {
            target_from_context = false;
        }
        let pane_session = if pinned.is_some() { None } else { pane_session };
        if let Some(name) = pinned.or(pane_session).or_else(|| {
            crate::session::resolve_routing_target_with(
                l_socket_name.as_deref(),
                None,
                &psmux_dir,
                route_warm.as_deref(),
            )
        }) {
            env::set_var("PSMUX_TARGET_SESSION", &name);
        }
    }
    
    // Keep command tails verbatim. Only the outer target consumed for routing
    // is removed; nested commands and argv after `--` retain their own `-t`.
    let cmd_args: Vec<&String> = command_index
        .map(|index| {
            args[index..]
                .iter()
                .enumerate()
                .filter(|(offset, _)| {
                    let absolute = index + *offset;
                    is_set_option_command || strip_target_position
                        .map_or(true, |target| absolute != target && absolute != target + 1)
                })
                .map(|(_, arg)| arg)
                .collect()
        })
        .unwrap_or_default();
    
    let cmd = cmd_args.first().map(|s| s.as_str()).unwrap_or("");

    // Issue #545: commands that operate on an EXISTING window/pane must fail
    // loudly (nonzero exit + stderr, tmux parity) when the -t target does not
    // resolve, instead of the server-side temp focus silently no-opping and
    // the command running against the active window. Same validators the
    // select-window/select-pane branches already use. Commands whose -t names
    // a destination that need not exist yet (move-window, break-pane, ...) or
    // that resolve their own targets are deliberately NOT listed.
    if matches!(cmd,
        "send-keys" | "send" | "capture-pane" | "capturep"
        | "rename-window" | "renamew" | "kill-pane" | "killp"
        | "clear-history" | "clearhist" | "list-panes" | "lsp"
        | "respawn-pane" | "respawnp" | "pipe-pane" | "pipep"
        | "resize-pane" | "resizep" | "display-message" | "display"
        // Issue #554: select-pane/select-window were left off this list, so
        // any ':'-bearing target (the fully-qualified form scripts use)
        // skipped validation entirely and exited 0 on a miss. Their older
        // per-arm validators are deleted; this shared one is a superset.
        | "select-pane" | "selectp" | "select-window" | "selectw"
        // Issue #656: split-window and select-layout take an EXISTING pane or
        // window as -t but were left off this list, so a bare %N never went
        // through the #627 owner resolution and was routed by recency. With a
        // second session alive the split reached a server that had no such
        // pane ("ERROR: can't find pane: %N" from the wrong session) and
        // select-layout silently re-laid-out the other session's active
        // window at exit 0.
        | "split-window" | "splitw"
        | "select-layout" | "selectl" | "next-layout" | "nextl"
        | "previous-layout" | "prevl"
        // Issue #793 follow up: these four go to the server fire and forget,
        // so the server's "can't find pane/window" never reached the caller
        // and `copy-mode -t %99` or `rotate-window -t s:9` exited 0 having
        // done nothing. tmux refuses all four (CMD_FIND_PANE/WINDOW, no
        // CANFAIL).
        | "rotate-window" | "rotatew" | "resize-window" | "resizew"
        | "copy-mode" | "send-prefix"
        | "list-windows" | "lsw" | "list-clients" | "lsc"
        | "choose-buffer" | "chooseb" | "choose-client"
        | "find-window" | "findw")
    {
        // The server answers a `show-options -q` whose target is not there.
        if !quiet_show_options(&args, command_index) {
            cli_validate_window_pane_target(l_socket_name.as_deref(), target_from_context);
        }
    } else if let Some(full) = env::var("PSMUX_TARGET_FULL")
        .ok()
        // Only a -t on this command line: an inherited PSMUX_TARGET_FULL is
        // not a target the caller typed.
        .filter(|_| explicit_target.is_some() && !bare_id_target_is_client(cmd))
    {
        // Issue #1078: every other command that takes a pane or window `-t`
        // (set-option -p, run-shell, kill-window, respawn-pane, ...) went by
        // recency for a bare id several sessions own, and acted on whichever
        // session was newest at exit 0. Only the owner question is asked here;
        // a missing id is left to the command as before.
        if let Some(id) = bare_id_of_target(&full) {
            cli_resolve_unqualified_id(l_socket_name.as_deref(), id, bare_id_kind(id), target_from_context);
        }
    }
    // The same for a source `-s` (break-pane -s %1, join-pane -s %1): the
    // command goes to the routed session, which acted on its own `%1` whatever
    // the caller meant. Routing follows `-t` or the caller's pane, so a
    // source is only checked for ambiguity, never rerouted.
    if let Some(index) = command_index.filter(|i| source_id_command(&args[*i])) {
        let tail = &args[index + 1..];
        let end = crate::cli::outer_target_scan_end(&args[index], tail);
        if let Some(src) = tail[..end].iter().position(|a| a == "-s").and_then(|p| tail.get(p + 1)) {
            if let Some(id) = bare_id_of_target(src) {
                cli_refuse_ambiguous_source(l_socket_name.as_deref(), id, target_from_context);
            }
        }
    }

    // A command list goes to the server whole, past the first command's arm,
    // which would rebuild the request from its own flags and drop the rest.
    // Commands that leave the session it was routed to run on their own.
    if let Some(list) = &command_list {
        if !matches!(cmd, "new-session" | "new") {
            let routed = env::var("PSMUX_TARGET_SESSION").unwrap_or_else(|_| "default".to_string());
            std::process::exit(run_command_list_on(
                list, &list.commands, &routed, true, l_socket_name.as_deref(),
            ));
        }
    }

    // Handle help and version flags first
    match cmd {
        "-h" | "--help" | "help" => {
            print_help();
            return Ok(());
        }
        "-V" | "-v" | "--version" | "version" => {
            print_version();
            return Ok(());
        }
        // Without -F the rows need no server; -F takes the server route below,
        // where the format engine is.
        "list-commands" | "lscm" if crate::list_commands::ListCommandsArgs::parse(&cmd_args[1..]).format.is_none() => {
            let args = crate::list_commands::ListCommandsArgs::parse(&cmd_args[1..]);
            match crate::list_commands::render(&args, &mut |_, e| crate::list_commands::default_row(e)) {
                Ok(text) => print!("{}", text),
                Err(e) => {
                    eprintln!("psmux: {}", e);
                    std::process::exit(1);
                }
            }
            return Ok(());
        }
        // Hidden internal command for empirical preview rendering tests.
        // Usage: psmux _render-preview <session> <win_id> <width> <height>
        // Fetches the window-dump and renders it via the SAME render_layout_json
        // the choose-tree/choose-session preview uses, then prints the resulting
        // buffer as ANSI text to stdout. Lets us compare REAL vs PREVIEW.
        "_render-preview" => {
            if cmd_args.len() < 5 {
                eprintln!("usage: psmux _render-preview <session> <win_id> <width> <height>");
                std::process::exit(2);
            }
            let sess = cmd_args[1].clone();
            let win_id: usize = cmd_args[2].parse().expect("win_id must be a number");
            let w: u16 = cmd_args[3].parse().expect("width must be a number");
            let h: u16 = cmd_args[4].parse().expect("height must be a number");
            let preview_state = match crate::preview::fetch_preview_window_state(&sess, win_id) {
                Some(state) => state,
                None => { eprintln!("failed to fetch window-dump for {}:@{}", sess, win_id); std::process::exit(3); }
            };
            let (border_style, active_border_style) = preview_state.pane_border_styles(
                crate::client::pane_border_default_style(false),
                crate::client::pane_border_default_style(true),
            );
            let crate::types::PreviewWindowState {
                layout,
                border_lines,
                border_indicators,
                pane_border_style: _,
                pane_active_border_style: _,
                floating_pane_focused,
            } = preview_state;
            use ratatui::Terminal;
            use ratatui::backend::TestBackend;
            use ratatui::layout::Rect;
            use ratatui::style::Color;
            let backend = TestBackend::new(w, h);
            let mut term = Terminal::new(backend).unwrap();
            term.draw(|f| {
                let area = Rect::new(0, 0, w, h);
                crate::preview::render_preview_layout(
                    f,
                    &layout,
                    area,
                    border_style,
                    active_border_style,
                    crate::border_lines::border_chars(&border_lines),
                    border_indicators,
                    floating_pane_focused,
                );
            }).unwrap();
            // Dump the buffer as ANSI escape sequences so colors are visible.
            let buf = term.backend().buffer().clone();
            let area = buf.area;
            use std::io::Write;
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            for y in 0..area.height {
                let mut last_fg: Option<Color> = None;
                let mut last_bg: Option<Color> = None;
                for x in 0..area.width {
                    let cell = &buf.content[(y as usize) * (area.width as usize) + (x as usize)];
                    let fg = cell.style().fg;
                    let bg = cell.style().bg;
                    if fg != last_fg || bg != last_bg {
                        let _ = write!(out, "\x1b[0m");
                        if let Some(c) = fg { let _ = write!(out, "{}", color_to_ansi(c, true)); }
                        if let Some(c) = bg { let _ = write!(out, "{}", color_to_ansi(c, false)); }
                        last_fg = fg;
                        last_bg = bg;
                    }
                    let _ = write!(out, "{}", cell.symbol());
                }
                let _ = writeln!(out, "\x1b[0m");
            }
            return Ok(());
        }
        _ => {}
    }

    match cmd {
        // kill-server MUST be handled early before any potential fall-through
        "kill-server" => {
            // `-a`/`--all` is the psmux-only escape hatch that keeps the old
            // machine-wide sweep; everything else is tmux's socket-scoped kill.
            let mut kill_all = false;
            for a in cmd_args.iter().skip(1) {
                match a.as_str() {
                    "-a" | "--all" => kill_all = true,
                    "--" => break,
                    s if s.starts_with('-') && s.len() > 1 => {
                        eprintln!("psmux: kill-server: unknown option '{}'", s);
                        std::process::exit(1);
                    }
                    _ => {}
                }
            }
            let psmux_dir = crate::paths::psmux_dir();
            // tmux's kill-server ends the server on the socket it was invoked
            // on: with `-L foo` that namespace, without it the default one.
            // Sessions on other sockets are somebody else's work and survive
            // (#649). `-a` opts back into the everything sweep.
            let scope = if kill_all {
                crate::session::KillScope::All
            } else {
                crate::session::KillScope::Namespace(l_socket_name.as_deref())
            };
            // A held standby (#734) is the namespace's live, empty server:
            // killing it is a kill, as tmux's kill-server of an empty server
            // exits 0.
            let held_before = crate::session::held_warm_base_in(
                std::path::Path::new(&psmux_dir),
                l_socket_name.as_deref(),
            )
            .is_some();
            let killed = crate::session::kill_servers_in_scope(
                std::path::Path::new(&psmux_dir),
                scope,
                None,
            );
            if killed == 0 && !kill_all && !held_before {
                // tmux's client cannot connect and prints `no server running on
                // <socket>` at exit 1; scripts (`tmux kill-server 2>/dev/null ||
                // true`) lean on that code, and an exit 0 here used to claim a
                // kill that never happened.
                match (shown_socket.as_deref(), l_socket_name.as_deref()) {
                    (Some(s), _) => eprintln!("psmux: no server running on {}", s),
                    (None, Some(l)) => eprintln!("psmux: no server running on {} (-L {})", psmux_dir, crate::session::namespace_label(l)),
                    (None, None) => eprintln!("psmux: no server running on {}", psmux_dir),
                }
                std::process::exit(1);
            }
            return Ok(());
        }
        "ls" | "list-sessions" => {
                // Parse -F (format) and -f (filter) flags
                let mut format_str: Option<String> = None;
                let mut filter_str: Option<String> = None;
                {
                    let mut i = 1;
                    while i < cmd_args.len() {
                        match cmd_args[i].as_str() {
                            "-F" => {
                                if let Some(f) = cmd_args.get(i + 1) {
                                    format_str = Some(f.to_string());
                                    i += 1;
                                }
                            }
                            s if s.starts_with("-F") && s.len() > 2 => {
                                format_str = Some(s[2..].to_string());
                            }
                            "-f" => {
                                if let Some(f) = cmd_args.get(i + 1) {
                                    filter_str = Some(f.to_string());
                                    i += 1;
                                }
                            }
                            s if s.starts_with('-') => {
                                // Unknown flag: error like tmux rather than ignoring it,
                                // so scripts (libtmux/tmuxp) see a nonzero exit.
                                eprintln!("psmux: list-sessions: unknown option '{}'", s);
                                std::process::exit(1);
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                }
                let dir = crate::paths::psmux_dir();
                // Compute namespace prefix for -L filtering
                let ns_prefix = l_socket_name.as_ref().map(|l| format!("{l}__"));
                // Servers that answered in this namespace, counted BEFORE the
                // -f filter is applied. tmux exits 1 with `no server running`
                // when there is nothing to list at all, but a filter that
                // matches nothing on a live server is an empty listing at
                // exit 0, and the two must stay distinguishable to scripts.
                let mut live_servers: usize = 0;
                // Servers we could not read (#809): reported on stderr as found.
                let mut unreadable_servers: usize = 0;
                if let Ok(entries) = std::fs::read_dir(&dir) {
                    for e in entries.flatten() {
                        if let Some(name) = e.file_name().to_str() {
                            if let Some((base, ext)) = name.rsplit_once('.') {
                                if ext == "port" {
                                    // Skip warm (standby) sessions — internal-only
                                    if crate::session::is_warm_session(base) { continue; }
                                    // Filter by -L namespace: when -L is given, only show
                                    // sessions with that prefix; when no -L, only show
                                    // sessions without any namespace prefix
                                    if let Some(ref pfx) = ns_prefix {
                                        if !base.starts_with(pfx.as_str()) { continue; }
                                    } else {
                                        if base.contains("__") { continue; }
                                    }
                                    // PID-anchor fast path: a dead entry would
                                    // otherwise cost a full TCP connect timeout
                                    // here (dead loopback ports can time out
                                    // rather than refuse on Windows). Reap it
                                    // and move on without touching the network.
                                    if crate::session::registry_pid_anchor_alive(base) == Some(false) {
                                        crate::session::remove_session_registry(base);
                                        continue;
                                    }
                                    if let Ok(port_str) = std::fs::read_to_string(e.path()) {
                                        if let Ok(_p) = port_str.trim().parse::<u16>() {
                                            let addr = format!("127.0.0.1:{}", port_str.trim());
                                            let conn = std::net::TcpStream::connect_timeout(
                                                &addr.parse().unwrap(),
                                                Duration::from_millis(200)
                                            );
                                            // Only prune a session that ACTIVELY refused (truly dead);
                                            // a timeout means busy-but-alive and must not be deleted.
                                            let refused = matches!(&conn, Err(e) if e.kind() == io::ErrorKind::ConnectionRefused);
                                            if let Ok(mut s) = conn {
                                                // Format expansion for variables like
                                                // pane_current_command/pane_current_path can
                                                // take 40+ ms each (OS process queries), so
                                                // 50 ms was too tight for multi-variable
                                                // format strings (e.g. libtmux's 123-field
                                                // format). 500 ms allows complex formats
                                                // while still detecting dead sessions quickly.
                                                let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
                                                // Read session key and authenticate
                                                let key_path = crate::paths::key_file(&base);
                                                if let Ok(key) = std::fs::read_to_string(&key_path) {
                                                    let _ = std::io::Write::write_all(&mut s, format!("AUTH {}\n", key.trim()).as_bytes());
                                                }
                                                // Use -F format if provided, otherwise session-info
                                                let query = if let Some(ref fmt) = format_str {
                                                    format!("list-sessions -F {}\n", crate::util::quote_arg(&fmt))
                                                } else {
                                                    "session-info\n".to_string()
                                                };
                                                let _ = std::io::Write::write_all(&mut s, query.as_bytes());
                                                let mut br = std::io::BufReader::new(s);
                                                // A server that refused us or did not answer in
                                                // time gets no row: an empty row or its ERROR
                                                // reply would read as a session (issue #809). It
                                                // is named on stderr and the exit code is 1, while
                                                // the servers that answered are still listed.
                                                let line = match crate::session::read_registry_reply(&mut br) {
                                                    crate::session::RegistryReply::Line(l) => l,
                                                    other => {
                                                        let shown = ns_prefix.as_ref()
                                                            .and_then(|p| base.strip_prefix(p.as_str()))
                                                            .unwrap_or(base);
                                                        if crate::session::report_unreadable_registry_server("list-sessions", base, shown, &other) {
                                                            unreadable_servers += 1;
                                                        }
                                                        continue;
                                                    }
                                                };
                                                live_servers += 1;
                                                // When -F format is provided, the server already
                                                // expanded it; use the result even if empty (tmux
                                                // prints an empty line for unknown format vars).
                                                // Only fall back to display_name when no -F was given.
                                                if format_str.is_some() || !line.trim().is_empty() {
                                                    let output = line.trim_end().to_string();
                                                    // Apply -f filter if provided.
                                                    // tmux -f accepts format expressions; support
                                                    // the common #{==:#{session_name},NAME} pattern
                                                    // as well as a plain substring fallback.
                                                    if let Some(ref flt) = filter_str {
                                                        let passes = if let Some(target) = flt
                                                            .strip_prefix("#{==:#{session_name},")
                                                            .and_then(|s| s.strip_suffix('}'))
                                                        {
                                                            // Compare port-file display name against literal
                                                            let display_name = if let Some(ref pfx) = ns_prefix {
                                                                base.strip_prefix(pfx.as_str()).unwrap_or(base)
                                                            } else {
                                                                base
                                                            };
                                                            display_name == target
                                                        } else {
                                                            // Fallback: plain substring match
                                                            output.contains(flt.as_str())
                                                        };
                                                        if !passes { continue; }
                                                    }
                                                    println!("{}", output);
                                                } else {
                                                    // Strip namespace prefix for display (e.g. "foo__dev" -> "dev")
                                                    let display_name = if let Some(ref pfx) = ns_prefix {
                                                        base.strip_prefix(pfx.as_str()).unwrap_or(base)
                                                    } else {
                                                        base
                                                    };
                                                    if let Some(ref flt) = filter_str {
                                                        let passes = if let Some(target) = flt
                                                            .strip_prefix("#{==:#{session_name},")
                                                            .and_then(|s| s.strip_suffix('}'))
                                                        {
                                                            display_name == target
                                                        } else {
                                                            display_name.contains(flt.as_str())
                                                        };
                                                        if !passes { continue; }
                                                    }
                                                    println!("{}", display_name); 
                                                }
                                            } else if refused {
                                                // Actively refused → truly dead. Remove the WHOLE
                                                // set: dropping the `.port` alone would strand its
                                                // siblings where no sweep can reach them (#530).
                                                crate::session::remove_session_registry_files(&e.path());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                // A held standby (#734) is a live server with no session:
                // tmux lists nothing and exits 0 for it.
                let held_server = crate::session::held_warm_base_in(
                    std::path::Path::new(&dir),
                    l_socket_name.as_deref(),
                )
                .is_some();
                if unreadable_servers > 0 {
                    // A listing with a server missing is not a complete answer.
                    let _ = io::stdout().flush();
                    std::process::exit(1);
                }
                if live_servers == 0 && !held_server {
                    // Nothing answered: no user session in this namespace (a
                    // `__warm__` standby is not a session). tmux prints
                    // `no server running on <socket>` and exits 1 here, and
                    // scripts lean on that code (`tmux ls || start`), so an
                    // empty listing at exit 0 was a portability trap.
                    match (shown_socket.as_deref(), l_socket_name.as_deref()) {
                        (Some(s), _) => eprintln!("psmux: no server running on {}", s),
                        (None, Some(l)) => eprintln!("psmux: no server running on {} (-L {})", dir, crate::session::namespace_label(l)),
                        (None, None) => eprintln!("psmux: no server running on {}", dir),
                    }
                    std::process::exit(1);
                }
                return Ok(());
            }
            "a" | "at" | "attach" | "attach-session" => {
                // Search cmd_args (skips binary name + global flags). Skip
                // cmd_args[0] which is the subcommand itself ("a"/"attach"/etc),
                // otherwise argv[0] (the exe path or subcommand name) gets
                // picked up as the target session name.
                let sub_args: Vec<&String> = cmd_args.iter().skip(1).copied().collect();
                // Explicit -t target takes precedence over every fallback (issue #408).
                // The global argument scan above STRIPS -t (and its value) out of
                // cmd_args, so re-reading it from sub_args here always missed and the
                // resolution fell through to resolve_last_session_name_ns — meaning
                // `attach-session -t NAME` reattached to whatever session was used
                // last instead of NAME. Read -t from the full, unstripped argv so the
                // requested target always wins. Works for both subcommand-position
                // (`attach-session -t s2`) and global-position (`-t s2 attach-session`).
                let explicit_target = args.iter().any(|a| a == "-t")
                    || sub_args.iter().any(|a| !a.starts_with('-'));
                let name = args
                    .iter()
                    .position(|a| a == "-t")
                    .and_then(|i| args.get(i + 1))
                    .map(|target| {
                        let session = crate::cli::parse_target(target)
                            .session
                            .unwrap_or_else(|| target.clone());
                        if let Some(ref l) = l_socket_name {
                            format!("{}__{}", l, session)
                        } else {
                            session
                        }
                    })
                    .or_else(|| {
                        // Accept positional argument as target session name
                        // (e.g. "psmux attach work" without -t flag)
                        let t_val_idx = sub_args.iter().position(|a| *a == "-t").map(|i| i + 1);
                        sub_args.iter().enumerate().find_map(|(i, a)| {
                            if !a.starts_with('-') && Some(i) != t_val_idx {
                                Some(if let Some(ref l) = l_socket_name {
                                    format!("{}__{}", l, a)
                                } else {
                                    (*a).clone()
                                })
                            } else {
                                None
                            }
                        })
                    })
                    .or_else(resolve_default_session_name)
                    .or_else(|| crate::session::resolve_last_session_name_ns(l_socket_name.as_deref()))
                    .unwrap_or_else(|| {
                        if let Some(ref l) = l_socket_name {
                            format!("{}__0", l)
                        } else {
                            "0".to_string()
                        }
                    });
                // #362: tmux runs `new-session` from the config at server start,
                // so `attach-session` works even with no server running. psmux has
                // no persistent server, so when no session exists yet and the
                // config requests a new-session, bootstrap it: delegate to our own
                // `new-session` (which loads the config, then creates the session
                // and attaches in this same console). The child is marked as the
                // config's session (below), so it does not run the config's
                // `new-session` line again and there is no recursion. Honour
                // the config's new-session args (e.g. -s NAME) but drop -d/-D so we
                // attach rather than leave it detached.
                if crate::session::list_session_names_ns(l_socket_name.as_deref()).is_empty() {
                    if let Some(ns_args) = crate::config::config_new_session_args() {
                        let exe = env::current_exe()?;
                        let mut child = std::process::Command::new(exe);
                        if let Some(ref l) = l_socket_name { child.arg("-L").arg(crate::session::namespace_label(l)); }
                        // The child attaches, so it carries this client's `-T`.
                        if client_flag_features.bits() != 0 {
                            child.arg("-T").arg(client_flag_features.to_string());
                        }
                        // This is the config's `new-session`, run for it, so
                        // the session runs only some of the config's commands
                        // (config::made_session_runs): its own `new-session`
                        // line would be a duplicate of this one.
                        child.env(crate::config::CONFIG_SESSION_ENV, "1");
                        child.arg("new-session");
                        for a in ns_args.iter().filter(|a| a.as_str() != "-d" && a.as_str() != "-D") {
                            child.arg(a);
                        }
                        let _ = child.status()?;
                        return Ok(());
                    }
                }
                // tmux refuses to attach to a session that is not there:
                // `can't find session: NAME`, exit 1. psmux resolved the name and
                // then fell straight through to the client, where the non-tty
                // guard further down printed the version and returned success, so
                // a scripted `attach -t missing` reported OK for a session that
                // never existed (#29). Probe before committing to the attach.
                //
                // The gate is STRICT here (issue #605): a connect that does not
                // complete means no server, whatever error the OS chose to
                // report. The lenient reading let a stale registry entry pass
                // the gate and the raw winsock error surfaced from the client.
                let shown = l_socket_name
                    .as_deref()
                    .and_then(|l| name.strip_prefix(&format!("{}__", l)))
                    .unwrap_or(&name)
                    .to_string();
                if !probe_session_alive_strict(&name) {
                    // Nothing is listening on the registered port. Reap the
                    // entry so the next `ls`/`attach` does not re-litigate it,
                    // unless the pid anchor still vouches for a live server.
                    if crate::session::registry_pid_anchor_alive(&name) != Some(true) {
                        crate::session::remove_session_registry(&name);
                    }
                    // tmux wording: a bare `attach` that finds nothing to attach
                    // to says `no sessions`; only an explicit target names the
                    // session it could not find. The fallback name here was
                    // never typed by the user (it came from last_session or the
                    // `0` default), so echoing it back would blame a session
                    // they never asked for.
                    // A control client gets it as the %error reply to its
                    // command line command (issue #857).
                    if !explicit_target
                        && crate::session::list_session_names_ns(l_socket_name.as_deref()).is_empty()
                    {
                        command_line_error_exit(control_mode, "psmux: ", "no sessions");
                    } else {
                        command_line_error_exit(
                            control_mode, "psmux: ", &format!("can't find session: {}", shown));
                    }
                }
                // tmux cmd-attach-session.c: a -t naming a window or pane
                // (`s:1`, `s:@3`, `s:0.1`) is looked up as a pane, and that
                // window becomes the session's current one and that pane its
                // active pane before the client attaches. Only the session
                // half was read here, so `attach -t s:0` showed whatever window
                // was current. A window or pane that is not there is an error,
                // as in tmux (`can't find window: 9`).
                if let Some(raw) = args.iter().position(|a| a == "-t").and_then(|i| args.get(i + 1)) {
                    let pt = crate::cli::parse_target(raw);
                    if pt.window.is_some() || pt.window_name.is_some() || pt.pane.is_some() {
                        if let Ok((port, key)) = crate::cross_session::resolve_session(&name) {
                            if let Err(e) = crate::cross_session::validate_switch_target(port, &key, &pt) {
                                command_line_error_exit(control_mode, "psmux: ", &e);
                            }
                            crate::cross_session::preselect_window_pane(port, &key, raw, &pt);
                        }
                    }
                }
                env::set_var("PSMUX_SESSION_NAME", name);
                env::set_var("PSMUX_SESSION_DISPLAY_NAME", shown);
                env::set_var("PSMUX_REMOTE_ATTACH", "1");
                // `attach -r` / `attach -f read-only` (issue #724). The flag was
                // parsed and dropped, so a read only client could type and no
                // tool could tell it apart from a writable one.
                let flags = crate::cli::attach_client_flags(sub_args.iter().map(|s| s.as_str()));
                flags.to_env();
                scrollback = flags.scrollback.then_some(flags);
            }
            "server" => {
                // #798: every server process starts here; only per-session goes on.
                crate::server::shared::gate_server_process();
                // Internal command - run headless server (used when spawning background server)
                let name = args.iter().position(|a| a == "-s").and_then(|i| args.get(i+1)).map(|s| s.clone()).unwrap_or_else(|| "default".to_string());
                // Last line of defence for a name no registry file can carry:
                // every client refuses it first, so this is a direct spawn.
                if crate::session::unstorable_name_char(&name).is_some() {
                    eprintln!("invalid session name: {}", crate::util::visual_escape_message(&name));
                    std::process::exit(1);
                }
                // Parse -L socket name for namespace isolation
                let server_socket_name = args.iter().position(|a| a == "-L").and_then(|i| args.get(i+1)).map(|s| crate::session::namespace_key(s));
                // Check for initial command via -c flag (shell-wrapped)
                let initial_cmd = args.iter().position(|a| a.as_str() == "-c").and_then(|i| args.get(i+1)).map(|s| s.clone());
                // Parse start directory via -d flag
                let srv_start_dir = args.iter().position(|a| a == "-d").and_then(|i| args.get(i+1)).map(|s| s.clone());
                // Parse window name via -n flag
                let srv_window_name = args.iter().position(|a| a == "-n").and_then(|i| args.get(i+1)).map(|s| s.clone());
                // Parse initial dimensions via -x / -y flags
                let srv_init_width = args.iter().position(|a| a == "-x").and_then(|i| args.get(i+1)).and_then(|s| s.parse::<u16>().ok());
                let srv_init_height = args.iter().position(|a| a == "-y").and_then(|i| args.get(i+1)).and_then(|s| s.parse::<u16>().ok());
                // Either may be missing: the server takes the other from
                // `default-size` once the config has run (cmd-new-session.c:255-266).
                let srv_init_size = (srv_init_width, srv_init_height);
                // Parse session group target via -g flag
                let srv_group_target = args.iter().position(|a| a == "-g").and_then(|i| args.get(i+1)).map(|s| s.clone());
                // Parse -e environment variables (may appear multiple times)
                let srv_env_vars = crate::util::collect_server_session_env_args(&args).map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidInput, e)
                })?;
                // Check for raw command after -- (direct execution)
                let raw_cmd: Option<Vec<String>> = args.iter().position(|a| a == "--").map(|pos| {
                    args.iter().skip(pos + 1).cloned().collect()
                }).filter(|v: &Vec<String>| !v.is_empty());
                // The server that spawned a warm standby (`pid:creation`), so
                // the standby can tell that a kill-server ended it.
                if let Some(spec) = args.iter().position(|a| a == "--spawner").and_then(|i| args.get(i + 1)) {
                    crate::server::set_warm_spawner(spec);
                }
                // A session a config file's `new-session` made; run_server
                // reads the mark from the environment, as from the CLI's.
                if args.iter().any(|a| a == crate::config::CONFIG_SESSION_ARG) {
                    env::set_var(crate::config::CONFIG_SESSION_ENV, "1");
                }
                return run_server(name, server_socket_name, initial_cmd, raw_cmd, srv_start_dir, srv_window_name, srv_init_size, srv_group_target, srv_env_vars);
            }
            "new-session" | "new" => {
                crate::startup_trace::mark("cli.dispatch");
                // #798: shared mode never reaches the per session code below.
                crate::server::shared::gate_server_start(l_socket_name.as_deref());
                // Nesting guard is applied AFTER flag parsing below, once we know
                // whether -d (detached) was requested. A detached session never
                // grabs the current terminal, so nesting it is harmless and must
                // be allowed (issue #424). Only an attaching new-session takes
                // over the terminal and warrants the nesting warning.
                // Strict getopt-style parsing for new-session flags.
                // tmux template: "Ac:dDe:EF:f:n:Ps:t:x:Xy:"
                // Flags that take a value (letter followed by ':'):
                //   -s (session name), -n (window name), -F (format),
                //   -c (start dir), -x (width), -y (height), -e (env),
                //   -f (client flags), -t (target session)
                // Boolean flags: -A, -d, -D, -E, -P, -X
                let mut session_name: Option<String> = None;
                let mut detached = false;
                let mut print_info = false;
                let mut format_str: Option<String> = None;
                let mut window_name: Option<String> = None;
                let mut start_dir: Option<String> = None;
                let mut attach_if_exists = false;
                let mut client_flags = crate::cli::ClientFlags::default();
                let mut init_width: Option<u16> = None;
                let mut init_height: Option<u16> = None;
                let mut group_target: Option<String> = None;
                let mut env_vars: Vec<(String, String)> = Vec::new();
                let mut positional_args: Vec<String> = Vec::new();
                let mut raw_cmd_after_dd: Option<Vec<String>> = None;

                {
                    let mut i = 1; // skip command name (cmd_args[0])
                    while i < cmd_args.len() {
                        let a = cmd_args[i].as_str();
                        if a == "--" {
                            // Everything after -- is raw command
                            raw_cmd_after_dd = Some(cmd_args[i+1..].iter().map(|s| s.to_string()).collect());
                            break;
                        }
                        // tmux uses getopt, which allows combined short flags
                        // like `-As main` (= `-A -s main`) or `-dP` (= `-d -P`).
                        // We expand combined flags inline.
                        if !a.starts_with('-') {
                            // Positional argument — collect it and everything after
                            positional_args.extend(cmd_args[i..].iter().map(|s| s.to_string()));
                            break;
                        }

                        let chars: Vec<char> = if a.len() > 2 && !a.starts_with("--") {
                            a[1..].chars().collect()
                        } else if a.len() == 2 {
                            vec![a.chars().nth(1).unwrap()]
                        } else {
                            // Unknown long flag, skip
                            i += 1; continue;
                        };

                        let mut k = 0;
                        while k < chars.len() {
                            let c = chars[k];
                            // Value-consuming flags: when in a combined group,
                            // remaining chars after the flag letter are the value (getopt style).
                            // If no remaining chars, the value is the next cmd_args element.
                            macro_rules! consume_value {
                                () => {{
                                    if k + 1 < chars.len() {
                                        // Rest of this arg is the value (e.g., -F#{fmt})
                                        let val: String = chars[k+1..].iter().collect();
                                        (val, true)
                                    } else {
                                        // Value is the next arg
                                        i += 1;
                                        let val = if i < cmd_args.len() { cmd_args[i].to_string() } else { String::new() };
                                        (val, true)
                                    }
                                }};
                            }
                            match c {
                            's' => { let (v, _) = consume_value!(); session_name = Some(v); break; }
                            'n' => { let (v, _) = consume_value!(); window_name = Some(v); break; }
                            'F' => { let (v, _) = consume_value!(); format_str = Some(v.trim_matches('"').to_string()); break; }
                            'c' => { let (v, _) = consume_value!(); start_dir = Some(v.trim_matches('"').to_string()); break; }
                            'x' => { let (v, _) = consume_value!(); init_width = v.parse::<u16>().ok(); break; }
                            'y' => { let (v, _) = consume_value!(); init_height = v.parse::<u16>().ok(); break; }
                            'e' => {
                                let (v, _) = consume_value!();
                                match crate::util::parse_new_session_e_value_token(
                                    Some(v.as_str()),
                                ) {
                                    Ok(pair) => env_vars.push(pair),
                                    Err(msg) => {
                                        return Err(io::Error::new(io::ErrorKind::InvalidInput, msg));
                                    }
                                }
                                break;
                            }
                            'f' => { let (v, _) = consume_value!(); client_flags.apply(&v); break; }
                            't' => { let (v, _) = consume_value!(); group_target = Some(v); break; }
                            // Boolean flags
                            'd' => { detached = true; }
                            'P' => { print_info = true; }
                            'A' => { attach_if_exists = true; }
                            'D' | 'E' | 'X' => { /* ignored for compatibility */ }
                            _ => { /* unknown flag, skip */ }
                            }
                            k += 1;
                        }
                        i += 1;
                    }
                }

                // Prevent nesting only for an ATTACHING new-session (issue #424).
                // A detached (-d) session does not take over the current terminal,
                // so it is allowed to be created from inside an existing session,
                // matching tmux (which only warns for commands that grab the pty).
                // A popup is not a pane, so a session started from one is not
                // nested — util::inside_psmux_pane() draws the same line tmux
                // draws with its all_window_panes tty walk (#537).
                if !detached
                    && env::var("PSMUX_ALLOW_NESTING").ok().as_deref() != Some("1")
                    && crate::util::inside_psmux_pane()
                {
                    eprintln!("psmux: sessions should be nested with care, unset PSMUX_SESSION to force");
                    return Ok(());
                }
                scrollback = client_flags.scrollback.then_some(client_flags);
                // `-f read-only` is set for the client only where it attaches
                // (below): set here, the server spawned further down would
                // inherit it and hand it to every pane shell.

                let name = session_name.unwrap_or_else(|| {
                    // tmux-compatible: auto-generate numeric name (0, 1, 2, ...)
                    crate::session::next_session_name(l_socket_name.as_deref())
                });
                // Discussion #844: a default namespace name with `__` would
                // share its registry files with a session of an -L namespace.
                if let Some(msg) = crate::session::reserved_session_name_error(l_socket_name.as_deref(), &name) {
                    eprintln!("{}", msg);
                    std::process::exit(1);
                }
                // Compute port file base name: with -L namespace prefix if specified
                let port_file_base = crate::session::session_name_base(l_socket_name.as_deref(), &name);
                // Check for -- separator: everything after it is a raw command (direct execution)
                let raw_cmd_args: Option<Vec<String>> = raw_cmd_after_dd.filter(|v| !v.is_empty());
                // Parse initial command from positional args (legacy mode, no --)
                let initial_cmd: Option<String> = if raw_cmd_args.is_some() || positional_args.is_empty() {
                    None
                } else {
                    Some(positional_args.join(" "))
                };
                
                // Check if session already exists AND is actually running
                let psmux_dir = crate::paths::psmux_dir();
                let port_path = crate::paths::port_file(&port_file_base);
                // PID of the server we spawn on the cold path (None when we adopt
                // a warm server or attach to a remote one). The readiness gate
                // below uses it to fail fast if the freshly spawned server dies.
                let mut server_pid: Option<u32> = None;
                // Set when a held standby (#734) was claimed for this session.
                let mut held_claim_taken = false;
                if std::path::Path::new(&port_path).exists() {
                    // Verify server is actually running
                    let server_alive = if let Ok(port_str) = std::fs::read_to_string(&port_path) {
                        if let Ok(port) = port_str.trim().parse::<u16>() {
                            let addr = format!("127.0.0.1:{}", port);
                            std::net::TcpStream::connect_timeout(
                                &addr.parse().unwrap(),
                                Duration::from_millis(100)
                            ).is_ok()
                        } else { false }
                    } else { false };
                    
                    // Issue #774: the lookup above is case-insensitive, so a
                    // live `repro-case` answers for `REPRO-CASE`. tmux would
                    // create a second session; psmux keys every registry file,
                    // the single-server mutex and the warm claim on the name in
                    // a case-insensitive namespace, so it cannot keep the two
                    // apart. Refuse, name the session that is in the way, and
                    // never let `-A` attach to a session with another name.
                    let case_variant = if server_alive {
                        crate::session::registry_case_variant(&port_file_base)
                    } else {
                        None
                    };
                    if let Some(stored) = case_variant {
                        command_line_error_exit(control_mode, "", &format!(
                            "duplicate session: {} (differs only in case from session {}, which psmux cannot keep apart on Windows)",
                            name,
                            crate::session::display_session_name(l_socket_name.as_deref(), &stored)
                        ));
                    }
                    if server_alive {
                        if attach_if_exists {
                            // -A flag: attach to existing session instead of erroring
                            env::set_var("PSMUX_SESSION_NAME", &port_file_base);
                            env::set_var("PSMUX_REMOTE_ATTACH", "1");
                            client_flags.to_env();
                            // The rest of a command list runs on it first.
                            let _ = run_new_session_list(command_list.as_ref(), &port_file_base, l_socket_name.as_deref());
                            // Skip server creation, jump straight to attach
                            // (handled at the bottom of this match block)
                        } else {
                            command_line_error_exit(
                                control_mode, "", &format!("duplicate session: {}", name));
                        }
                    } else {
                        // Stale port file - remove it and continue
                        let _ = std::fs::remove_file(&port_path);
                    }
                }
                
                // `-t`: the group the new session joins, and the target
                // session when it joins with it (crate::session_group).
                let remote_attach = env::var("PSMUX_REMOTE_ATTACH").ok().as_deref() == Some("1");
                let group_join = group_target
                    .as_deref()
                    .filter(|_| !remote_attach)
                    .map(|target| crate::session_group::resolve(l_socket_name.as_deref(), target, None));

                // If -A attached to an existing session, skip server creation
                // A committed warm claim's handoff file, removed once the wait below ends.
                let mut claim_left: Option<String> = None;
                if remote_attach {
                    // Already set up for attach — skip server spawn
                } else {
                // Fast path: try to claim a pre-spawned warm server.
                // The warm server has config loaded and shell already running,
                // so claiming it avoids the full cold-start latency.
                // Only eligible when no custom command/dir is requested.
                // Skipped when PSMUX_NO_WARM=1 is set or config has 'set -g warm off'.
                // Also skipped when a custom config file is specified (-f or PSMUX_CONFIG_FILE)
                // because the warm server loaded the default config, not the custom one.
                // Also skipped when -x/-y request an explicit size: the warm server
                // was spawned with the default geometry, and tmux guarantees that
                // `new-session -d -x W -y H` yields a session of exactly that size.
                let warm_disabled = std::env::var("PSMUX_NO_WARM").map(|v| v == "1" || v == "true").unwrap_or(false)
                    || crate::config::is_warm_disabled_by_config();
                let has_custom_config = f_config_file.is_some() || std::env::var("PSMUX_CONFIG_FILE").is_ok();
                // A session a config file's `new-session` makes runs only some
                // of the config's commands, and a claimed standby loads the
                // config again with all of them (config::CONFIG_SESSION_ENV),
                // so it starts a server of its own, which inherits the mark.
                let config_session = env::var_os(crate::config::CONFIG_SESSION_ENV).is_some();
                // Issue #734: when the namespace's standby is its live EMPTY
                // server (held by `start-server` + `exit-empty off`, or just
                // started by the `start-server` this command is queued
                // behind), it is the server tmux would create this session
                // in, so the session must land in it whatever the flags are:
                // a caller that captured the server's pid relies on it. The
                // eligibility rules below exist because a pool spare must be
                // indistinguishable from a cold spawn; here the opposite is
                // asked for, and the flags a claim cannot carry are applied
                // to the claimed session afterwards. `-f` is ignored exactly
                // as tmux ignores it for a server that is already running.
                let held_claim = group_target.is_none()
                    && crate::session::cli_must_claim_standby(
                        &std::path::PathBuf::from(&psmux_dir),
                        l_socket_name.as_deref(),
                        env::var(crate::session::ROUTE_WARM_ENV).ok().as_deref(),
                    );
                // A claim carries no group (`claim-session` has no field for it), so
                // a grouped session starts a server of its own with `-g`.
                let claimed_warm = if held_claim || (group_join.is_none() && !warm_disabled && !has_custom_config && !config_session && initial_cmd.is_none() && raw_cmd_args.is_none() && start_dir.is_none() && env_vars.is_empty() && init_width.is_none() && init_height.is_none()) {
                    let warm_base = if let Some(ref l) = l_socket_name {
                        format!("{}____warm__", l)
                    } else {
                        "__warm__".to_string()
                    };
                    let warm_port_path = crate::paths::port_file(&warm_base);
                    // Atomically CLAIM the warm server before connecting. The
                    // __warm__.port file is a shared handoff: under rapid
                    // new-session, several clients could read the SAME file (and
                    // OS ephemeral-port reuse can make a stale entry point at an
                    // already-claimed server), which intermittently dropped a
                    // session. Renaming the port file is atomic on the same dir,
                    // so exactly one client wins the claim; losers cold-spawn.
                    let warm_port_opt = std::fs::read_to_string(&warm_port_path)
                        .ok()
                        .and_then(|s| s.trim().parse::<u16>().ok());
                    let claim_path = format!("{}\\{}.claiming.{}", psmux_dir, warm_base, std::process::id());
                    if let Some(warm_port) = warm_port_opt {
                        if std::fs::rename(&warm_port_path, &claim_path).is_ok() {
                            let warm_addr = format!("127.0.0.1:{}", warm_port);
                            let result = if std::net::TcpStream::connect_timeout(
                                &warm_addr.parse().unwrap(),
                                Duration::from_millis(100),
                            ).is_ok() {
                                let warm_key = crate::session::read_session_key(&warm_base).unwrap_or_default();
                                if !warm_key.is_empty() && !crate::session::standby_build_matches(&warm_base) {
                                    // A standby left by another build
                                    // (#1211): end it and start cold.
                                    crate::session::retire_standby(&warm_addr, &warm_key);
                                    false
                                } else if !warm_key.is_empty() {
                                    // A held claim (#734) may carry `-c`: the
                                    // standby re-homes to it as it would to the
                                    // client's directory.
                                    let client_cwd = start_dir.clone().or_else(|| {
                                        std::env::current_dir()
                                            .ok()
                                            .and_then(|p| p.to_str().map(|s| s.to_string()))
                                    });
                                    // -p carries this shell's PSMUX_PRIORITY (or the
                                    // config value) onto the standby, which set its
                                    // own class before this shell existed (#608).
                                    let claim_prio = crate::platform::claim_priority_arg();
                                    // -e hands the standby THIS shell's whole
                                    // environment, which is what a cold spawn
                                    // would have given it (#659).
                                    let claim_env = crate::client_env::write_own_environment(
                                        &crate::client_env::claim_env_file(&warm_base),
                                    );
                                    let env_flag = match claim_env {
                                        Some(ref p) => format!(" -e {}", crate::util::quote_arg(p)),
                                        None => String::new(),
                                    };
                                    // -n makes the window name part of the claim
                                    // itself (#674). It used to be a separate
                                    // rename-window sent after the OK, with its
                                    // result discarded: the session was visible
                                    // under the standby's pool name until it
                                    // landed, and when it did not land at all the
                                    // window kept the pool name with
                                    // automatic-rename still on and the rename
                                    // walk then named it after the shell.
                                    let name_flag = match window_name {
                                        Some(ref wn) => format!(" -n {}", crate::util::quote_arg(wn)),
                                        None => String::new(),
                                    };
                                    // -E carries the same block inline, last on the line so a
                                    // standby that predates it ignores the value as a third
                                    // positional; a current one never opens the -e file (see
                                    // client_env::own_environment_hex).
                                    // A held claim (#1149) carries `-x`/`-y`: the session
                                    // takes them as its size, as a cold spawn
                                    // does, so later windows are made at it.
                                    let mut size_flag = String::new();
                                    if held_claim {
                                        if let Some(w) = init_width { size_flag.push_str(&format!(" -x {}", w)); }
                                        if let Some(h) = init_height { size_flag.push_str(&format!(" -y {}", h)); }
                                    }
                                    // `-d`: no client will size this session, so it
                                    // takes `default-size` as tmux's new-session -d
                                    // does (cmd-new-session.c:255-266).
                                    if detached {
                                        size_flag.push_str(" -d");
                                    }
                                    let inline_flag = format!(" -E {}", crate::client_env::own_environment_hex());
                                    let claim_cmd = if let Some(ref cwd) = client_cwd {
                                        format!("claim-session {} {} -p {}{}{}{}{}\n", crate::util::quote_arg(&name), crate::util::quote_arg(cwd), crate::util::quote_arg(&claim_prio), env_flag, name_flag, size_flag, inline_flag)
                                    } else {
                                        format!("claim-session {} -p {}{}{}{}{}\n", crate::util::quote_arg(&name), crate::util::quote_arg(&claim_prio), env_flag, name_flag, size_flag, inline_flag)
                                    };
                                    match crate::session::send_auth_cmd_response(
                                        &warm_addr, &warm_key,
                                        claim_cmd.as_bytes(),
                                    ) {
                                        Ok(resp) if resp.contains("OK") => {
                                            // The window name is already in place:
                                            // it rode along on the claim above and
                                            // the server applied it before this OK
                                            // (#674).
                                            // Apply -e environment variables to the claimed warm session
                                            if !env_vars.is_empty() {
                                                let new_key = crate::session::read_session_key(&port_file_base).unwrap_or_default();
                                                for (k, v) in &env_vars {
                                                    let _ = crate::session::send_auth_cmd(
                                                        &warm_addr, &new_key,
                                                        format!("set-environment {} {}\n", crate::util::quote_arg(k), crate::util::quote_arg(v)).as_bytes(),
                                                    );
                                                }
                                            }
                                            true
                                        }
                                        // Explicit rejection: the server answered
                                        // but it is NOT a warm server (e.g. a stale
                                        // __warm__.port left pointing at an already-
                                        // claimed session, or OS ephemeral-port reuse
                                        // routing us to a live non-warm server). This
                                        // claim will NEVER produce our session, so do
                                        // NOT commit — fall through to a clean cold
                                        // spawn. The stale handoff file was already
                                        // consumed (renamed to .claiming then removed
                                        // below), so the bad warm pointer self-heals
                                        // and the next open is fast again. Without
                                        // this, we would wait the full port-file
                                        // timeout (~5s) for a session that never
                                        // appears and then fail the open entirely.
                                        Ok(resp) if resp.contains("ERR") => false,
                                        // We have ALREADY atomically claimed this
                                        // warm (won the .port rename) and sent
                                        // claim-session to a live server, so it WILL
                                        // become our session. A slow/missing response
                                        // here must NOT trigger a cold spawn: doing so
                                        // would create a SECOND server with the same
                                        // name (duplicate -> desynced .port/.key ->
                                        // the session appears lost). Commit to the
                                        // claim; the post-claim port-wait below
                                        // verifies completion (and errors cleanly if
                                        // the warm somehow died mid-claim).
                                        _ => true,
                                    }
                                } else { false }
                            } else {
                                // Connect failed: the warm is dead and will NOT become
                                // our session, so a cold spawn is correct (no duplicate
                                // is possible because nothing claimed this name).
                                false
                            };
                            // The server writes <session>.port on a successful
                            // claim; our renamed handoff file is then orphaned,
                            // so remove it. On failure this also ensures the
                            // dead/stale warm entry does not linger. A committed
                            // claim keeps it until the wait for <session>.port
                            // below ends: a claim committed on a timeout may
                            // not have that file yet, and until it does the
                            // claim is the standby's only registry entry (#1217).
                            if result {
                                claim_left = Some(claim_path.clone());
                            } else {
                                let _ = std::fs::remove_file(&claim_path);
                            }
                            // Same for the environment handoff (#659): the
                            // server deletes it as it reads it, so this only
                            // catches a claim that never got that far.
                            let _ = std::fs::remove_file(crate::client_env::claim_env_file(&warm_base));
                            result
                        } else {
                            // Lost the claim race (another client renamed it
                            // first) or the file vanished — fall back to cold spawn.
                            false
                        }
                    } else { false }
                } else { false };

                held_claim_taken = held_claim && claimed_warm;
                if claimed_warm { crate::startup_trace::mark("cli.warm.claimed"); }
                if !claimed_warm {
                // Cold path: spawn a background server from scratch
                let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("psmux"));
                let mut server_args: Vec<String> = vec!["server".into(), "-s".into(), name.clone()];
                // Pass -L socket name to server for namespace isolation
                if let Some(ref l) = l_socket_name {
                    server_args.push("-L".into());
                    server_args.push(crate::session::namespace_label(l));
                }
                // Pass initial command if provided
                if let Some(ref init_cmd) = initial_cmd {
                    server_args.push("-c".into());
                    server_args.push(init_cmd.clone());
                }
                // Pass start directory to server
                if let Some(ref dir) = start_dir {
                    server_args.push("-d".into());
                    server_args.push(dir.clone());
                }
                // Pass window name to server
                if let Some(ref wn) = window_name {
                    server_args.push("-n".into());
                    server_args.push(wn.clone());
                }
                // Pass initial dimensions to server
                if let Some(w) = init_width {
                    server_args.push("-x".into());
                    server_args.push(w.to_string());
                }
                if let Some(h) = init_height {
                    server_args.push("-y".into());
                    server_args.push(h.to_string());
                }
                // Pass session group to server
                if let Some(ref join) = group_join {
                    server_args.push("-g".into());
                    server_args.push(join.group.clone());
                }
                // Pass -e environment variables to server
                for (k, v) in &env_vars {
                    server_args.push("-e".into());
                    server_args.push(format!("{}={}", k, v));
                }
                // Pass raw command args (direct execution) if -- was used
                if let Some(ref raw_args) = raw_cmd_args {
                    server_args.push("--".into());
                    for a in raw_args {
                        server_args.push(a.clone());
                    }
                }
                // On Windows, mark parent's stdout/stderr as non-inheritable before
                // spawning the server. This prevents the server from inheriting
                // PowerShell's redirect pipes (which would cause the parent to hang
                // waiting for the pipe to close). The server creates its own ConPTY
                // handles so it doesn't need the parent's stdio.
                #[cfg(windows)]
                {
                    #[link(name = "kernel32")]
                    extern "system" {
                        fn GetStdHandle(nStdHandle: u32) -> *mut std::ffi::c_void;
                        fn SetHandleInformation(hObject: *mut std::ffi::c_void, dwMask: u32, dwFlags: u32) -> i32;
                    }
                    const STD_OUTPUT_HANDLE: u32 = 0xFFFFFFF5u32; // -11i32 as u32
                    const STD_ERROR_HANDLE: u32 = 0xFFFFFFF4u32;  // -12i32 as u32
                    const HANDLE_FLAG_INHERIT: u32 = 0x00000001;
                    unsafe {
                        let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
                        let stderr = GetStdHandle(STD_ERROR_HANDLE);
                        SetHandleInformation(stdout, HANDLE_FLAG_INHERIT, 0);
                        SetHandleInformation(stderr, HANDLE_FLAG_INHERIT, 0);
                    }
                }
                // Spawn server with a hidden console window via CreateProcessW.
                // This gives ConPTY a real console while keeping the window invisible.
                #[cfg(windows)]
                { server_pid = Some(crate::platform::spawn_server_hidden(&exe, &server_args)?);
                  crate::startup_trace::mark("cli.server.spawn"); }
                #[cfg(not(windows))]
                {
                    let mut cmd = std::process::Command::new(&exe);
                    for a in &server_args { cmd.arg(a); }
                    cmd.stdin(std::process::Stdio::null());
                    cmd.stdout(std::process::Stdio::null());
                    cmd.stderr(std::process::Stdio::null());
                    let _child = cmd.spawn().map_err(|e| io::Error::new(io::ErrorKind::Other, format!("failed to spawn server: {e}")))?;
                }
                } // end if !claimed_warm (cold path)
                } // end else (not PSMUX_REMOTE_ATTACH)
                
                // Wait for server to create port file (up to 5 seconds)
                // Poll fast (10ms) — the server writes the port file early,
                // before spawning ConPTY/pwsh, so it should appear quickly.
                //
                // Wait for the server to become READY before returning, gating on
                // ACTUAL readiness rather than mere socket reachability. The server
                // writes its .port file and binds/accepts BEFORE it creates the
                // initial window and BEFORE its main request loop runs; under load
                // any of those steps can take seconds. The old tight check (5s port
                // poll + one 100ms connect) wrongly declared a slow-but-healthy
                // server dead — and even deleted its .port file, orphaning a live
                // session. Instead, loop until one of these terminal conditions:
                //
                //   READY (rc=0):
                //     - .port present + readable + a TCP connect succeeds, AND
                //     - for detached sessions, list-windows is non-empty (the
                //       initial window exists). list-windows is answered only by
                //       the main loop, which runs only after create_window, so a
                //       non-empty reply IS the "command finished server-side"
                //       signal — matching how tmux gates on command completion.
                //
                //   FAST-FAIL (rc=1), so we NEVER block on a doomed server:
                //     - .port vanished after we first saw it: the server hit a
                //       create_window failure / panic (its panic hook removes the
                //       .port) and exited. The client never deletes the .port
                //       itself — the server owns it.
                //     - the server PROCESS we spawned has died: covers a hard kill
                //       / abrupt exit / any path that skips the panic-hook cleanup
                //       and would otherwise leave a stale .port. We only consult
                //       this AFTER the readiness check fails for the iteration, so
                //       a healthy reachable server is never declared dead.
                //
                //   DEADLINE (rc=1): a hard 15s upper bound. The fast-fail signals
                //     above catch every real failure within ~20ms, so in practice
                //     this only ever fires for the pathological "process alive but
                //     create_window genuinely hangs forever" case — bounded, never
                //     an infinite hang. 15s comfortably exceeds the measured worst
                //     case window-creation latency under heavy concurrent load
                //     (~9s), so it does not reintroduce false failures.
                env::set_var("PSMUX_TARGET_SESSION", &port_file_base);
                // Wall-clock second this attempt began — used to tell a fresh
                // server-startup.log (this failure) from a stale one (issue #370).
                let attempt_start_epoch = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let ready_deadline = std::time::Instant::now() + Duration::from_secs(15);
                let mut port_seen = false;
                let mut ready = false;
                let mut poll_step_ms: u64 = READY_POLL_FIRST_MS;
                // The backoff below starts at 1ms, and without the 1ms timer
                // period every one of those sub-tick sleeps rounds up to
                // Windows' default 15.6ms per-process tick, which would make
                // the early probes that catch a warm claim fire no sooner than
                // the flat 20ms interval they replaced. Held only across this
                // wait: a CLI invocation that is not waiting on anything has no
                // use for a high resolution timer. See src/timer_res.rs.
                crate::timer_res::set_high(true);
                loop {
                    if std::path::Path::new(&port_path).exists() {
                        port_seen = true;
                        let connectable = std::fs::read_to_string(&port_path).ok()
                            .and_then(|s| s.trim().parse::<u16>().ok())
                            .map(|port| {
                                let addr = format!("127.0.0.1:{}", port);
                                std::net::TcpStream::connect_timeout(
                                    &addr.parse().unwrap(),
                                    Duration::from_millis(200),
                                ).is_ok()
                            })
                            .unwrap_or(false);
                        if connectable {
                            if !detached {
                                // Attached: connectivity is enough — we attach below.
                                ready = true;
                                break;
                            }
                            // Detached: also require the initial window to exist.
                            // A non-empty, non-error reply means >0 windows: the
                            // default (tmux-text) list-windows is "" for zero
                            // windows (not the `-J` JSON form, whose empty value
                            // "[]" is non-empty), and only the main loop answers
                            // it, after create_window. The non-error guard rejects
                            // a racing auth failure — see detached_list_windows_ready.
                            if let Ok(resp) = send_control_with_response("list-windows\n".to_string()) {
                                if detached_list_windows_ready(&resp) { ready = true; break; }
                            }
                        }
                    } else if port_seen {
                        // .port vanished after appearing → server cleaned up and exited.
                        break;
                    }
                    // Readiness not met this iteration → consult the process-death
                    // fast-fail signal (cold path only; None when we adopted a warm
                    // or remote server). A dead PID here means the server exited
                    // without leaving a usable session.
                    if let Some(pid) = server_pid {
                        if !crate::platform::process_is_alive(pid) { break; }
                    }
                    if std::time::Instant::now() >= ready_deadline { break; }
                    std::thread::sleep(Duration::from_millis(poll_step_ms));
                    poll_step_ms = next_ready_poll_step_ms(poll_step_ms);
                }
                crate::timer_res::set_high(false);
                if let Some(claim) = claim_left.take() {
                    let _ = std::fs::remove_file(claim);
                }
                crate::startup_trace::mark(if ready { "cli.ready" } else { "cli.ready.failed" });
                if !ready {
                    eprintln!("psmux: failed to create session '{}'", name);
                    // Issue #370: surface the real reason instead of leaving it
                    // buried in ~/.psmux/server-startup.log. The detached server
                    // records the concrete spawn failure (e.g. a bad
                    // default-shell path) there before exiting; echo it so the
                    // user isn't left guessing why their config "silently" failed.
                    if let Some((reason, log_path)) =
                        crate::server::read_fresh_startup_error(attempt_start_epoch, &port_file_base)
                    {
                        eprintln!("psmux: {}", reason);
                        eprintln!("psmux: full startup diagnostics in {}", log_path);
                    }
                    std::process::exit(1);
                }

                // Session came up. Surface any non-fatal config parse warnings
                // (unknown command/option, malformed value) the server recorded
                // during config load, so a typo'd ~/.psmux.conf is not silently
                // ignored (issue #370 follow-up). Printed before attaching so it
                // is visible in the terminal / scrollback.
                surface_config_warnings(attempt_start_epoch, detached);

                // The target session joins the group with it.
                if let Some((group, base)) = group_join.as_ref().and_then(|j| j.mark.as_ref().map(|b| (j.group.as_str(), b.as_str()))) {
                    crate::session_group::mark(base, group);
                }

                // A held claim (#734) took the standby whatever the flags were;
                // what the claim itself could not carry is applied now, so the
                // session matches what a cold spawn with these flags creates.
                if held_claim_taken {
                    for line in crate::session::held_claim_followups(
                        initial_cmd.as_deref(),
                        raw_cmd_args.as_deref(),
                        start_dir.as_deref(),
                    ) {
                        match send_control_with_response(line) {
                            Ok(resp) if resp.trim_start().starts_with("ERROR") => {
                                eprintln!("psmux: {}", resp.trim_start().trim_start_matches("ERROR:").trim());
                                std::process::exit(1);
                            }
                            Ok(_) => {}
                            Err(e) => {
                                eprintln!("psmux: {}", e);
                                std::process::exit(1);
                            }
                        }
                    }
                }

                // `new-session -d -s x \; split-window`: the rest of the list
                // runs on the session just made, as in tmux, after -P's line
                // and before attaching. It used to become the new pane's shell
                // command, which failed at once and took the session with it.
                if detached {
                    // The readiness wait above already confirmed the initial
                    // window exists. If -P, print the pane info before returning.
                    if print_info {
                        // Query the server for pane info using display-message
                        let fmt = if let Some(ref f) = format_str {
                            f.clone()
                        } else {
                            // tmux default: new-session -P prints "session_name:"
                            "#{session_name}:".to_string()
                        };
                        // Quoted, so the server's tokenizer does not re-split
                        // the format: tabs and runs of spaces in a `-F` record
                        // used to come back as single spaces (#734 follow up).
                        match send_control_with_response(format!("display-message -p {}\n", crate::util::quote_arg(&fmt))) {
                            Ok(resp) => { let trimmed = resp.trim(); if !trimmed.is_empty() { println!("{}", trimmed); } }
                            // The caller asked where the session landed and
                            // relies on the line (a launcher reads the window
                            // it made from it). Losing it silently at exit 0
                            // told the caller nothing was made.
                            Err(e) => {
                                eprintln!("psmux: new-session: session '{}' was created, but its -P reply was lost: {}",
                                    name, e);
                                std::process::exit(1);
                            }
                        }
                    }
                    let list_status = run_new_session_list(command_list.as_ref(), &port_file_base, l_socket_name.as_deref());
                    if list_status != 0 {
                        std::process::exit(list_status);
                    }
                    return Ok(());
                } else {
                    // The client attaches whatever the list did, as tmux's
                    // does (it is attached before the rest of the list runs).
                    let _ = run_new_session_list(command_list.as_ref(), &port_file_base, l_socket_name.as_deref());
                    // User wants attached session - set env vars to attach
                    env::set_var("PSMUX_SESSION_NAME", &port_file_base);
                    env::set_var("PSMUX_REMOTE_ATTACH", "1");
                    client_flags.to_env();
                    // Continue to attach below...
                }
            }
            "new-window" | "neww" => {
                // Strict getopt-style parsing for new-window flags.
                // tmux template: "ac:dDe:F:kn:Pt:S:"
                let mut name_arg: Option<String> = None;
                let mut detached = false;
                let mut print_info = false;
                let mut format_str: Option<String> = None;
                let mut start_dir: Option<String> = None;
                let mut title_arg: Option<String> = None;
                let mut empty_flag = false;
                let mut env_args: Vec<String> = Vec::new();
                let mut nw_positional: Vec<String> = Vec::new();
                let mut nw_saw_ddash = false;
                let mut placement_flags = String::new();
                {
                    let mut i = 1;
                    while i < cmd_args.len() {
                        let a = cmd_args[i].as_str();
                        if a == "--" { nw_saw_ddash = true; nw_positional.extend(cmd_args[i+1..].iter().map(|s| s.to_string())); break; }
                        match a {
                            "-n" => { i += 1; if i < cmd_args.len() { name_arg = Some(cmd_args[i].trim_matches('"').to_string()); } }
                            "-F" => { i += 1; if i < cmd_args.len() { format_str = Some(cmd_args[i].trim_matches('"').to_string()); } }
                            s if s.starts_with("-F") && s.len() > 2 => { format_str = Some(s[2..].trim_matches('"').to_string()); }
                            "-c" => { i += 1; if i < cmd_args.len() { start_dir = Some(cmd_args[i].trim_matches('"').to_string()); } }
                            "-T" => { i += 1; if i < cmd_args.len() { title_arg = Some(cmd_args[i].trim_matches('"').to_string()); } }
                            // -e KEY=VALUE environment for the new pane (#489)
                            "-e" => { i += 1; if i < cmd_args.len() { env_args.push(cmd_args[i].trim_matches('"').to_string()); } }
                            // -t travels as the TARGET line (PSMUX_TARGET_FULL).
                            "-t" => { i += 1; }
                            "-d" => { detached = true; }
                            "-P" => { print_info = true; }
                            "-E" => { empty_flag = true; }
                            // Placement flags (tmux cmd-new-window.c): -S is a
                            // plain flag, not one taking a value.
                            "-a" => { placement_flags.push_str(" -a"); }
                            "-b" => { placement_flags.push_str(" -b"); }
                            "-k" => { placement_flags.push_str(" -k"); }
                            "-S" => { placement_flags.push_str(" -S"); }
                            "-D" => { /* ignored for compatibility */ }
                            // A cluster of plain flags such as -dk or -dP.
                            _ if a.len() > 2 && a.starts_with('-') && a[1..].chars().all(|c| "dPEabkSD".contains(c)) => {
                                for c in a[1..].chars() {
                                    match c {
                                        'd' => detached = true,
                                        'P' => print_info = true,
                                        'E' => empty_flag = true,
                                        'a' | 'b' | 'k' | 'S' => placement_flags.push_str(&format!(" -{}", c)),
                                        _ => {}
                                    }
                                }
                            }
                            _ if a.starts_with('-') => { /* unknown flag, skip */ }
                            _ => { nw_positional.extend(cmd_args[i..].iter().map(|s| s.to_string())); break; }
                        }
                        i += 1;
                    }
                }
                // cwd parity: a command-line new-window with no -c must open in
                // the CALLER's cwd, not the server's (session) cwd. tmux picks a
                // new window's cwd from three cases — an explicit -c, an attached
                // client (session start dir), or a detached client (the caller's
                // dir); the three cases are spelled out in tmux's own source. Each
                // psmux CLI call is a one-shot detached client, so default -c to
                // our current dir when the user gave none. Tradeoff: this defeats
                // the warm-pane fast path for command-line new-window (the warm
                // pane lives in the server's cwd) — interactive prefix-c, which
                // never routes through here, keeps it.
                if start_dir.is_none() {
                    if let Ok(cwd) = std::env::current_dir() {
                        start_dir = Some(cwd.to_string_lossy().into_owned());
                    }
                }
                // The new pane gets this client's PATH (#829, tmux spawn.c).
                if let Some(kv) = crate::cli::client_path_env_value(&cmd_args, std::env::var_os("PATH").as_deref()) {
                    env_args.insert(0, kv);
                }
                let cmd_arg = nw_positional.join(" ");
                let cmd_arg = cmd_arg.as_str();
                let mut cmd_line = "new-window".to_string();
                if detached { cmd_line.push_str(" -d"); }
                if print_info { cmd_line.push_str(" -P"); }
                if empty_flag { cmd_line.push_str(" -E"); }
                cmd_line.push_str(&placement_flags);
                if let Some(ref fmt) = format_str {
                    cmd_line.push_str(&format!(" -F {}", crate::util::quote_arg(&fmt)));
                }
                if let Some(name) = &name_arg {
                    cmd_line.push_str(&format!(" -n {}", crate::util::quote_arg(&name)));
                }
                if let Some(t) = &title_arg {
                    cmd_line.push_str(&format!(" -T {}", crate::util::quote_arg(&t)));
                }
                if let Some(dir) = &start_dir {
                    cmd_line.push_str(&format!(" -c {}", crate::util::quote_arg(&dir)));
                }
                for ev in &env_args {
                    cmd_line.push_str(&format!(" -e {}", crate::util::quote_arg(&ev)));
                }
                // tmux parity (#582): a multi-token `-- prog args...` argv is
                // exec'd directly by the server, so forward the tokens
                // individually behind the `--` marker instead of collapsing
                // them into one shell string.
                if nw_saw_ddash && nw_positional.len() > 1 {
                    cmd_line.push_str(" --");
                    for tok in &nw_positional {
                        cmd_line.push_str(&format!(" {}", crate::util::quote_arg(tok)));
                    }
                } else if !cmd_arg.is_empty() {
                    cmd_line.push_str(&format!(" {}", crate::util::quote_arg(&cmd_arg)));
                }
                cmd_line.push('\n');
                // Always read the reply: an index in use or a window the -t
                // cannot find is tmux's error on stderr at exit 1, where the
                // old fire and forget send exited 0 having done nothing.
                // The reply comes once the window exists, however long the
                // spawn takes (tmux's client waits too); the server bounds it
                // (connection.rs SPAWN_REPLY_WAIT). A 3 s read bound here cut
                // a slow spawn's -P output to nothing.
                let resp = crate::session::send_control_with_response_wait(cmd_line)?;
                if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                    eprintln!("psmux: {}", msg.trim_end());
                    std::process::exit(1);
                }
                if print_info {
                    print!("{}", resp);
                }
                return Ok(());
            }
            "split-window" | "splitw" => {
                // split-pane and splitp are tmux's default command aliases for
                // split-window (options-table.c, issue #426): they reach this
                // arm through the server's alias table (run_cli_alias).
                // Strict getopt-style parsing for split-window flags.
                // tmux template: "bc:de:F:fhIl:p:Pt:vZ"
                let mut flag = "-v";
                let mut detached = false;
                let mut print_info = false;
                let mut format_str: Option<String> = None;
                let mut start_dir: Option<String> = None;
                let mut size_pct: Option<String> = None;
                let mut size_cells: Option<String> = None;
                let mut title_arg: Option<String> = None;
                let mut env_args: Vec<String> = Vec::new();
                let mut zoom_after_split = false;
                let mut before = false;
                let mut full = false;
                // -k / -m message: the new pane stays until a key is typed in
                // it (cmd-split-window.c:256-262).
                let mut keep = false;
                let mut keep_message: Option<String> = None;
                let mut sw_positional: Vec<String> = Vec::new();
                let mut sw_saw_ddash = false;
                {
                    let mut i = 1;
                    while i < cmd_args.len() {
                        let a = cmd_args[i].as_str();
                        if a == "--" { sw_saw_ddash = true; sw_positional.extend(cmd_args[i+1..].iter().map(|s| s.to_string())); break; }
                        match a {
                            "-F" => { i += 1; if i < cmd_args.len() { format_str = Some(cmd_args[i].trim_matches('"').to_string()); } }
                            s if s.starts_with("-F") && s.len() > 2 => { format_str = Some(s[2..].trim_matches('"').to_string()); }
                            "-c" => { i += 1; if i < cmd_args.len() { start_dir = Some(cmd_args[i].trim_matches('"').to_string()); } }
                            "-T" => { i += 1; if i < cmd_args.len() { title_arg = Some(cmd_args[i].trim_matches('"').to_string()); } }
                            "-m" => { i += 1; if i < cmd_args.len() { keep_message = Some(cmd_args[i].to_string()); } }
                            "-p" => { i += 1; if i < cmd_args.len() { size_pct = Some(cmd_args[i].to_string()); size_cells = None; } }
                            "-l" => { i += 1; if i < cmd_args.len() { let v = cmd_args[i].to_string(); if v.ends_with('%') { size_pct = Some(v); size_cells = None; } else { size_cells = Some(v); size_pct = None; } } }
                            // -e KEY=VALUE environment for the new pane (#489)
                            "-e" => { i += 1; if i < cmd_args.len() { env_args.push(cmd_args[i].trim_matches('"').to_string()); } }
                            "-t" => { i += 1; /* skip value */ }
                            "-h" => { flag = "-h"; }
                            "-v" => { flag = "-v"; }
                            "-d" => { detached = true; }
                            "-P" => { print_info = true; }
                            "-Z" => { zoom_after_split = true; }
                            // -b: new pane before (top/left); -f: full window
                            // width/height (tmux SPAWN_BEFORE / SPAWN_FULLSIZE).
                            "-b" => { before = true; }
                            "-f" => { full = true; }
                            "-k" => { keep = true; }
                            "-I" => { /* ignored for compatibility */ }
                            // A cluster of argument-less flags (`-hb`, `-fvd`).
                            _ if a.len() > 2 && a[1..].chars().all(|c| "bdfhIkPvZ".contains(c)) => {
                                for c in a[1..].chars() {
                                    match c {
                                        'h' => flag = "-h", 'v' => flag = "-v",
                                        'd' => detached = true, 'P' => print_info = true,
                                        'Z' => zoom_after_split = true, 'b' => before = true,
                                        'f' => full = true, 'k' => keep = true, _ => {}
                                    }
                                }
                            }
                            _ if a.starts_with('-') => { /* unknown flag, skip */ }
                            _ => { sw_positional.extend(cmd_args[i..].iter().map(|s| s.to_string())); break; }
                        }
                        i += 1;
                    }
                }
                // cwd parity (same as new-window): a command-line split with no
                // -c must open in the CALLER's cwd, not the server's (session)
                // cwd. Each psmux CLI call is a one-shot detached client, so
                // default -c to our current dir when none given.
                if start_dir.is_none() {
                    if let Ok(cwd) = std::env::current_dir() {
                        start_dir = Some(cwd.to_string_lossy().into_owned());
                    }
                }
                // The new pane gets this client's PATH (#829, tmux spawn.c).
                if let Some(kv) = crate::cli::client_path_env_value(&cmd_args, std::env::var_os("PATH").as_deref()) {
                    env_args.insert(0, kv);
                }
                let cmd_arg = sw_positional.join(" ");
                let cmd_arg = cmd_arg.as_str();
                let mut cmd_line = format!("split-window {}", flag);
                if detached { cmd_line.push_str(" -d"); }
                if print_info { cmd_line.push_str(" -P"); }
                if zoom_after_split { cmd_line.push_str(" -Z"); }
                if before { cmd_line.push_str(" -b"); }
                if full { cmd_line.push_str(" -f"); }
                if let Some(message) = &keep_message {
                    cmd_line.push_str(&format!(" -m {}", crate::util::quote_arg(message)));
                } else if keep {
                    cmd_line.push_str(" -k");
                }
                if let Some(ref fmt) = format_str {
                    cmd_line.push_str(&format!(" -F {}", crate::util::quote_arg(&fmt)));
                }
                if let Some(dir) = &start_dir {
                    cmd_line.push_str(&format!(" -c {}", crate::util::quote_arg(&dir)));
                }
                if let Some(t) = &title_arg {
                    cmd_line.push_str(&format!(" -T {}", crate::util::quote_arg(&t)));
                }
                if let Some(pct) = &size_pct {
                    cmd_line.push_str(&format!(" -p {}", pct));
                } else if let Some(cells) = &size_cells {
                    cmd_line.push_str(&format!(" -l {}", cells));
                }
                for ev in &env_args {
                    cmd_line.push_str(&format!(" -e {}", crate::util::quote_arg(&ev)));
                }
                // tmux parity (#582): a multi-token `-- prog args...` argv is
                // exec'd directly by the server; forward tokens individually
                // behind the `--` marker.
                if sw_saw_ddash && sw_positional.len() > 1 {
                    cmd_line.push_str(" --");
                    for tok in &sw_positional {
                        cmd_line.push_str(&format!(" {}", crate::util::quote_arg(tok)));
                    }
                } else if !cmd_arg.is_empty() {
                    cmd_line.push_str(&format!(" {}", crate::util::quote_arg(&cmd_arg)));
                }
                cmd_line.push('\n');
                // Waits for the pane like new-window above (SPAWN_REPLY_WAIT).
                if print_info {
                    let resp = crate::session::send_control_with_response_wait(cmd_line)?;
                    // #559: an ERROR reply must never masquerade as the new
                    // pane id. `-P -F '#{pane_id}'` is the documented way for
                    // scripts to capture the created pane; printing the error
                    // text to stdout with exit 0 hands the caller a bogus
                    // "id" it cannot distinguish from success (psmux-resurrect
                    // silently lost every split this way). A refused split
                    // answers with the same text as without -P (#1000).
                    let head = resp.trim_start();
                    if head.starts_with("ERROR") || head.starts_with("psmux: split-window: ") {
                        eprint!("{}", crate::cli::split_window_error_text(&resp));
                        std::process::exit(1);
                    }
                    print!("{}", resp);
                } else {
                    let resp = crate::session::send_control_with_response_wait(cmd_line)?;
                    if !resp.is_empty() {
                        eprint!("{}", crate::cli::split_window_error_text(&resp));
                        std::process::exit(1);
                    }
                }
                return Ok(());
            }
            "kill-pane" | "killp" => {
                // A -t naming nothing is the server's "can't find pane" (exit 1
                // in tmux); the fire-and-forget send dropped it and exited 0.
                // -a keeps the target and kills the window's other panes
                // (cmd-kill-pane.c:61); it was dropped here (#964).
                // Read as getopt reads it: `kill-pane -- -a` has no -a.
                let rest: Vec<&str> = cmd_args.iter().skip(1).map(|a| a.as_str()).collect();
                let all = crate::commands::own_flag_set("kill-pane", &rest, 'a');
                // -f filters the panes -a kills; without -a it is an error and
                // nothing is killed (cmd-kill-pane.c:56). It was dropped here
                // too, so `-a -f` killed every other pane.
                let filter = crate::commands::own_flag_value("kill-pane", &rest, 'f');
                if filter.is_some() && !all {
                    eprintln!("psmux: {}", crate::commands::KILL_PANE_F_WITHOUT_A);
                    std::process::exit(1);
                }
                let mut line = if all { "kill-pane -a".to_string() } else { "kill-pane".to_string() };
                if let Some(f) = filter {
                    line.push_str(" -f ");
                    line.push_str(&crate::util::quote_arg_if_needed(f));
                }
                line.push('\n');
                let resp = send_control_with_response(line)?;
                if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                    eprintln!("psmux: {}", msg.trim_end());
                    std::process::exit(1);
                }
                return Ok(());
            }
            "capture-pane" | "capturep" => {
                // Parse optional flags - cmd_args[0] is command, start from 1
                let mut cmd = "capture-pane".to_string();
                let mut print_stdout = false;
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-t" => {
                            if let Some(target) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", target));
                                i += 1;
                            }
                        }
                        "-S" => {
                            if let Some(start) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -S {}", start));
                                i += 1;
                            }
                        }
                        "-E" => {
                            if let Some(end) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -E {}", end));
                                i += 1;
                            }
                        }
                        "-p" => { cmd.push_str(" -p"); print_stdout = true; }
                        "-e" => { cmd.push_str(" -e"); }
                        "-J" => { cmd.push_str(" -J"); }
                        "-N" => { cmd.push_str(" -N"); }
                        // -P (pending partial sequence), -C (octal escape),
                        // -a (saved normal screen), -q (quiet) reach the
                        // server too (issue #810).
                        "-P" => { cmd.push_str(" -P"); }
                        "-C" => { cmd.push_str(" -C"); }
                        "-a" => { cmd.push_str(" -a"); }
                        "-q" => { cmd.push_str(" -q"); }
                        "-b" => {
                            if let Some(buf) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -b {}", buf));
                                i += 1;
                            }
                        }
                        a if a.len() > 2
                            && a.starts_with('-')
                            && !a.starts_with("--")
                            && a.chars().skip(1).all(|c| matches!(c, 'p' | 'e' | 'J' | 'N' | 'P' | 'C' | 'a' | 'q')) =>
                        {
                            // POSIX cluster of capture-pane booleans (-ep, -pe, -pJ, -eJ,
                            // -epJ, ...). -t/-S/-E/-b take a value, so they are NOT
                            // eligible for clustering.
                            if a.contains('p') { cmd.push_str(" -p"); print_stdout = true; }
                            if a.contains('e') { cmd.push_str(" -e"); }
                            if a.contains('J') { cmd.push_str(" -J"); }
                            if a.contains('N') { cmd.push_str(" -N"); }
                            for f in ['P', 'C', 'a', 'q'] {
                                if a.contains(f) { cmd.push_str(&format!(" -{}", f)); }
                            }
                        }
                        // Cluster ending in a value-taking flag: -pt <target>,
                        // -pet <target>, -pS <start>, etc.
                        a if a.len() > 2
                            && a.starts_with('-')
                            && !a.starts_with("--")
                            && {
                                let last = a.chars().last().unwrap_or(' ');
                                matches!(last, 't' | 'S' | 'E' | 'b')
                                    && a[1..a.len()-1].chars().all(|c| matches!(c, 'p' | 'e' | 'J' | 'N' | 'P' | 'C' | 'a' | 'q'))
                            } =>
                        {
                            let last = a.chars().last().unwrap();
                            // Expand boolean flags in the cluster
                            if a.contains('p') { cmd.push_str(" -p"); print_stdout = true; }
                            if a.contains('e') { cmd.push_str(" -e"); }
                            if a.contains('J') { cmd.push_str(" -J"); }
                            if a.contains('N') { cmd.push_str(" -N"); }
                            for f in ['P', 'C', 'a', 'q'] {
                                if a.contains(f) { cmd.push_str(&format!(" -{}", f)); }
                            }
                            // Consume the next arg as the value for the trailing flag
                            if let Some(val) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -{} {}", last, val));
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                if print_stdout {
                    let resp = send_control_with_response(cmd)?;
                    // `-a` with no alternate screen is tmux's error.
                    if let Some(msg) = resp.strip_prefix("ERROR: ") {
                        eprintln!("psmux: {}", msg.trim_end());
                        std::process::exit(1);
                    }
                    print!("{}", resp);
                } else {
                    send_control(cmd)?;
                }
                return Ok(());
            }
            // send-keys - Send keys to a pane (critical for scripting)
            "send-keys" | "send" | "send-key" => {
                let mut literal = false;
                let mut has_x = false;
                let mut has_hex = false;
                let mut reset = false;
                let mut repeat: Option<String> = None;
                let mut keys: Vec<String> = Vec::new();
                // Getopt-style parsing: -t consumes next arg, -l/-R/-X/-H are flags
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-l" => { literal = true; }
                        // A flag, reset the pane first (tmux); it used to
                        // become a key named __RESET__ that the shell got as text.
                        "-R" => { reset = true; }
                        "-X" => { has_x = true; }
                        "-H" => { has_hex = true; }
                        "-t" => { i += 1; } // consume target value (already handled globally)
                        // Repeat count. It used to be consumed and dropped
                        // here, so `send-keys -N 40 -X scroll-up` and
                        // `send-keys -N 3 x` ran once; the server already
                        // honours -N, it just never received it.
                        "-N" => { i += 1; repeat = cmd_args.get(i).map(|s| s.to_string()); }
                        _ => { keys.push(cmd_args[i].to_string()); }
                    }
                    i += 1;
                }
                let mut cmd = "send-keys".to_string();
                if literal { cmd.push_str(" -l"); }
                if has_x { cmd.push_str(" -X"); }
                if has_hex { cmd.push_str(" -H"); }
                if reset { cmd.push_str(" -R"); }
                if let Some(n) = repeat.as_deref() {
                    cmd.push_str(&format!(" -N {}", crate::util::quote_arg_if_needed(n)));
                }
                // Quote arguments that need it. quote_arg_if_needed escapes
                // backslashes as well as quotes inside the wrapping quotes,
                // matching what parse_command_line decodes there (#547) —
                // the old encoder escaped only `"`, so a quoted key ending
                // in `\` consumed the closing quote and swallowed the rest.
                // Unquoted values keep literal backslashes byte-exact
                // (Windows path separators).
                for k in keys {
                    cmd.push_str(&format!(" {}", crate::util::quote_arg_if_needed(&k)));
                }
                cmd.push('\n');
                if has_x {
                    // tmux: `send-keys -X` on a pane in no mode is
                    // "not in a mode" at exit 1 (cmd-send-keys.c).
                    let resp = send_control_with_response(cmd)?;
                    if resp.trim_start().starts_with("ERROR") {
                        eprintln!("{}", resp.trim_start().trim_start_matches("ERROR:").trim());
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                send_control(cmd)?;
                return Ok(());
            }
            // Base64 is the protocol boundary: unlike send-keys -l, it cannot
            // inject a second newline-delimited control command. It also avoids
            // nesting the payload inside PowerShell -EncodedCommand, which
            // crossed cmd.exe's 8191-character limit around 2 KiB of text.
            "send-paste" => {
                let normalized: Vec<&str> = cmd_args.iter().map(|arg| arg.as_str()).collect();
                send_control(build_send_paste_control(&normalized)?)?;
                return Ok(());
            }
            // select-pane - Select the active pane
            "select-pane" | "selectp" => {
                // The match below reads exact tokens, so split clusters first:
                // `select-pane -dt %2` reached the server as a bare select-pane.
                let cmd_args: Vec<String> = std::iter::once(cmd_args[0].clone())
                    .chain(crate::cli::expand_flag_clusters("select-pane", &cmd_args[1..]))
                    .collect();
                let mut cmd = "select-pane".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        "-T" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -T {}", crate::util::quote_arg(&t)));
                                i += 1;
                            }
                        }
                        "-P" => {
                            if let Some(s) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -P {}", crate::util::quote_arg(&s)));
                                i += 1;
                            }
                        }
                        "-D" => { cmd.push_str(" -D"); }
                        "-U" => { cmd.push_str(" -U"); }
                        "-L" => { cmd.push_str(" -L"); }
                        "-R" => { cmd.push_str(" -R"); }
                        "-l" => { cmd.push_str(" -l"); }
                        "-Z" => { cmd.push_str(" -Z"); }
                        "-m" => { cmd.push_str(" -m"); }
                        "-M" => { cmd.push_str(" -M"); }
                        "-e" => { cmd.push_str(" -e"); }
                        "-d" => { cmd.push_str(" -d"); }
                        _ => {}
                    }
                    i += 1;
                }
                // Target validation happens in the shared
                // cli_validate_window_pane_target() before dispatch (#554) —
                // the per-arm copy it replaced skipped every ':'-bearing
                // target, so the fully-qualified sess:win.pane form was the
                // only pane-addressing form with no error signal.
                cmd.push('\n');
                // #693 item 5: `select-pane -l` with no last pane is
                // "no last pane" at exit 1 (cmd-select-pane.c:176).
                let resp = send_control_with_response(cmd)?;
                if resp.trim_start().starts_with("ERROR") {
                    eprintln!("psmux: {}", resp.trim_start().trim_start_matches("ERROR:").trim());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // select-window - Select a window
            "select-window" | "selectw" => {
                let mut cmd = "select-window".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        "-l" => { cmd.push_str(" -l"); }
                        "-n" => { cmd.push_str(" -n"); }
                        "-p" => { cmd.push_str(" -p"); }
                        // -T: the current window as target toggles to the
                        // last one (cmd-select-window.c:131-138); it was
                        // dropped here, so the server never saw it.
                        "-T" => { cmd.push_str(" -T"); }
                        _ => {}
                    }
                    i += 1;
                }
                // Target validation happens in the shared
                // cli_validate_window_pane_target() before dispatch (#554);
                // it covers the ':' window form this arm used to check plus
                // the pane forms it never did.  The symbolic and offset forms
                // are deliberately NOT pre-validated there (only the server
                // knows what `!` or `{end}` resolves to), so the server's
                // reply is what makes them exit 1 (#693 item 4).
                cmd.push('\n');
                let resp = send_control_with_response(cmd)?;
                if resp.trim_start().starts_with("ERROR") {
                    eprintln!("psmux: {}", resp.trim_start().trim_start_matches("ERROR:").trim());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // list-panes - List all panes
            "list-panes" | "lsp" => {
                let mut all_sessions = false;
                let mut session_scope = false;
                let mut format_str: Option<String> = None;
                let mut target_session: Option<String> = None;
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-a" => { all_sessions = true; }
                        "-s" => { session_scope = true; }
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                target_session = Some(t.to_string());
                                i += 1;
                            }
                        }
                        "-F" => {
                            if let Some(f) = cmd_args.get(i + 1) {
                                format_str = Some(f.to_string());
                                i += 1;
                            }
                        }
                        s if s.starts_with("-F") && s.len() > 2 => {
                            format_str = Some(s[2..].to_string());
                        }
                        _ => {}
                    }
                    i += 1;
                }

                if all_sessions {
                    // Iterate over all session port files (like list-sessions does)
                    let dir = crate::paths::psmux_dir();
                    let ns_prefix = l_socket_name.as_ref().map(|l| format!("{l}__"));
                    let mut unreadable_servers: usize = 0;
                    if let Ok(entries) = std::fs::read_dir(&dir) {
                        for e in entries.flatten() {
                            if let Some(name) = e.file_name().to_str() {
                                if let Some((base, ext)) = name.rsplit_once('.') {
                                    if ext != "port" { continue; }
                                    if crate::session::is_warm_session(base) { continue; }
                                    if let Some(ref pfx) = ns_prefix {
                                        if !base.starts_with(pfx.as_str()) { continue; }
                                    } else if base.contains("__") { continue; }
                                    if let Ok(port_str) = std::fs::read_to_string(e.path()) {
                                        if let Ok(_p) = port_str.trim().parse::<u16>() {
                                            let addr = format!("127.0.0.1:{}", port_str.trim());
                                            let conn = std::net::TcpStream::connect_timeout(
                                                &addr.parse().unwrap(),
                                                Duration::from_millis(500),
                                            );
                                            // Only prune a session that ACTIVELY refused (truly dead);
                                            // a timeout means busy-but-alive and must not be deleted.
                                            let refused = matches!(&conn, Err(e) if e.kind() == io::ErrorKind::ConnectionRefused);
                                            if let Ok(mut s) = conn {
                                                let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
                                                let key_path = crate::paths::key_file(&base);
                                                if let Ok(key) = std::fs::read_to_string(&key_path) {
                                                    let _ = std::io::Write::write_all(&mut s, format!("AUTH {}\n", key.trim()).as_bytes());
                                                }
                                                // Send list-panes -s (all panes in this session) to each server
                                                let query = if let Some(ref fmt) = format_str {
                                                    format!("list-panes -s -F {}\n", crate::util::quote_arg(&fmt))
                                                } else {
                                                    "list-panes -s\n".to_string()
                                                };
                                                let _ = std::io::Write::write_all(&mut s, query.as_bytes());
                                                let _ = s.flush();
                                                let mut br = std::io::BufReader::new(s);
                                                // A refusal or a stalled server is named on
                                                // stderr and fails the listing, instead of its
                                                // ERROR reply being printed as a row (#809).
                                                let line = match crate::session::read_registry_reply(&mut br) {
                                                    crate::session::RegistryReply::Line(l) => l,
                                                    other => {
                                                        let shown = ns_prefix.as_ref()
                                                            .and_then(|p| base.strip_prefix(p.as_str()))
                                                            .unwrap_or(base);
                                                        if crate::session::report_unreadable_registry_server("list-panes", base, shown, &other) {
                                                            unreadable_servers += 1;
                                                        }
                                                        continue;
                                                    }
                                                };
                                                // Print all lines from this session
                                                if !line.trim().is_empty() {
                                                    print!("{}", line);
                                                }
                                                loop {
                                                    let mut next = String::new();
                                                    match std::io::BufRead::read_line(&mut br, &mut next) {
                                                        Ok(0) => break,
                                                        Ok(_) => {
                                                            if !next.trim().is_empty() {
                                                                print!("{}", next);
                                                            }
                                                        }
                                                        Err(_) => break,
                                                    }
                                                }
                                            } else if refused {
                                                // Whole set, not just port+key (#530).
                                                crate::session::remove_session_registry_files(&e.path());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if unreadable_servers > 0 {
                        let _ = io::stdout().flush();
                        std::process::exit(1);
                    }
                } else {
                    // Single session: build command and send to target session
                    let mut cmd = "list-panes".to_string();
                    if session_scope { cmd.push_str(" -s"); }
                    if let Some(ref t) = target_session {
                        cmd.push_str(&format!(" -t {}", t));
                    }
                    if let Some(ref f) = format_str {
                        cmd.push_str(&format!(" -F {}", crate::util::quote_arg(f.trim_matches('"'))));
                    }
                    cmd.push('\n');
                    let resp = send_control_with_response(cmd)?;
                    print!("{}", resp);
                }
                return Ok(());
            }
            // list-windows - List all windows
            "list-windows" | "lsw" => {
                let mut all_sessions = false;
                let mut json_mode = false;
                let mut format_str: Option<String> = None;
                let mut target_session: Option<String> = None;
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-a" => { all_sessions = true; }
                        "-J" => { json_mode = true; }
                        "-F" => {
                            if let Some(f) = cmd_args.get(i + 1) {
                                format_str = Some(f.to_string());
                                i += 1;
                            }
                        }
                        s if s.starts_with("-F") && s.len() > 2 => {
                            format_str = Some(s[2..].to_string());
                        }
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                target_session = Some(t.to_string());
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }

                if all_sessions {
                    // Iterate over all session port files (like list-sessions does)
                    let dir = crate::paths::psmux_dir();
                    let ns_prefix = l_socket_name.as_ref().map(|l| format!("{l}__"));
                    let mut unreadable_servers: usize = 0;
                    if let Ok(entries) = std::fs::read_dir(&dir) {
                        for e in entries.flatten() {
                            if let Some(name) = e.file_name().to_str() {
                                if let Some((base, ext)) = name.rsplit_once('.') {
                                    if ext != "port" { continue; }
                                    if crate::session::is_warm_session(base) { continue; }
                                    if let Some(ref pfx) = ns_prefix {
                                        if !base.starts_with(pfx.as_str()) { continue; }
                                    } else if base.contains("__") { continue; }
                                    if let Ok(port_str) = std::fs::read_to_string(e.path()) {
                                        if let Ok(_p) = port_str.trim().parse::<u16>() {
                                            let addr = format!("127.0.0.1:{}", port_str.trim());
                                            let conn = std::net::TcpStream::connect_timeout(
                                                &addr.parse().unwrap(),
                                                Duration::from_millis(500),
                                            );
                                            // Only prune a session that ACTIVELY refused (truly dead);
                                            // a timeout means busy-but-alive and must not be deleted.
                                            let refused = matches!(&conn, Err(e) if e.kind() == io::ErrorKind::ConnectionRefused);
                                            if let Ok(mut s) = conn {
                                                let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
                                                let key_path = crate::paths::key_file(&base);
                                                if let Ok(key) = std::fs::read_to_string(&key_path) {
                                                    let _ = std::io::Write::write_all(&mut s, format!("AUTH {}\n", key.trim()).as_bytes());
                                                }
                                                // Send list-windows to each server (without -a to avoid recursion)
                                                let query = if let Some(ref fmt) = format_str {
                                                    format!("list-windows -F {}\n", crate::util::quote_arg(&fmt))
                                                } else if json_mode {
                                                    "list-windows -J\n".to_string()
                                                } else {
                                                    "list-windows\n".to_string()
                                                };
                                                let _ = std::io::Write::write_all(&mut s, query.as_bytes());
                                                let _ = s.flush();
                                                let mut br = std::io::BufReader::new(s);
                                                // A refusal or a stalled server is named on
                                                // stderr and fails the listing, instead of its
                                                // ERROR reply being printed as a row (#809).
                                                let line = match crate::session::read_registry_reply(&mut br) {
                                                    crate::session::RegistryReply::Line(l) => l,
                                                    other => {
                                                        let shown = ns_prefix.as_ref()
                                                            .and_then(|p| base.strip_prefix(p.as_str()))
                                                            .unwrap_or(base);
                                                        if crate::session::report_unreadable_registry_server("list-windows", base, shown, &other) {
                                                            unreadable_servers += 1;
                                                        }
                                                        continue;
                                                    }
                                                };
                                                if !line.trim().is_empty() {
                                                    print!("{}", line);
                                                }
                                                loop {
                                                    let mut next = String::new();
                                                    match std::io::BufRead::read_line(&mut br, &mut next) {
                                                        Ok(0) => break,
                                                        Ok(_) => {
                                                            if !next.trim().is_empty() {
                                                                print!("{}", next);
                                                            }
                                                        }
                                                        Err(_) => break,
                                                    }
                                                }
                                            } else if refused {
                                                // Whole set, not just port+key (#530).
                                                crate::session::remove_session_registry_files(&e.path());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if unreadable_servers > 0 {
                        let _ = io::stdout().flush();
                        std::process::exit(1);
                    }
                } else {
                    // Single session: build command and send to target session
                    let mut cmd = "list-windows".to_string();
                    if json_mode { cmd.push_str(" -J"); }
                    if let Some(ref f) = format_str {
                        cmd.push_str(&format!(" -F {}", crate::util::quote_arg(f.trim_matches('"'))));
                    }
                    if let Some(ref t) = target_session {
                        cmd.push_str(&format!(" -t {}", t));
                    }
                    cmd.push('\n');
                    let resp = send_control_with_response(cmd)?;
                    print!("{}", resp);
                }
                return Ok(());
            }
            // kill-window - Kill a window
            "kill-window" | "killw" => {
                let mut cmd = "kill-window".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        "-a" => { cmd.push_str(" -a"); }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                // #559: the server already answers "ERROR: can't find window"
                // for a bad -t, but the fire-and-forget send discarded it and
                // exited 0 — a silent no-op (tmux exits 1). Read the reply.
                let resp = send_control_with_response(cmd)?;
                if !resp.trim().is_empty() {
                    eprint!("{}", resp);
                    std::process::exit(1);
                }
                return Ok(());
            }
            // detach-client - Gracefully detach attached client(s) (issue #275)
            "detach-client" | "detach" => {
                let mut t_target: Option<String> = None;
                let mut s_target: Option<String> = None;
                let mut detach_all = false;
                let mut kill_parent = false;
                let mut shell_cmd: Option<String> = None;
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-a" => { detach_all = true; }
                        "-P" => { kill_parent = true; }
                        "-t" => {
                            if let Some(v) = cmd_args.get(i + 1) {
                                t_target = Some(v.to_string());
                                i += 1;
                            }
                        }
                        "-s" => {
                            if let Some(v) = cmd_args.get(i + 1) {
                                s_target = Some(v.to_string());
                                i += 1;
                            }
                        }
                        "-E" => {
                            if let Some(v) = cmd_args.get(i + 1) {
                                shell_cmd = Some(v.to_string());
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                // Apply -L namespace prefix to -s session lookup so users can
                // target a namespaced session by its short name. -s is a target
                // session in tmux (cmd-detach-client.c, CMD_FIND_SESSION), so
                // `=name` (exact match) and `$N` resolve as they do for
                // kill-session -t (#825).
                let session_for_routing = if let Some(s) = &s_target {
                    let resolved = crate::cli::parse_target(s)
                        .session
                        .unwrap_or_else(|| crate::cli::strip_exact_match_prefix(s).to_string());
                    crate::session::namespaced_session_base(l_socket_name.as_deref(), &resolved)
                } else {
                    env::var("PSMUX_TARGET_SESSION").unwrap_or_else(|_| {
                        if let Some(ref l) = l_socket_name {
                            format!("{}__{}", l, "default")
                        } else {
                            "default".to_string()
                        }
                    })
                };
                env::set_var("PSMUX_TARGET_SESSION", &session_for_routing);

                // Build the command to forward.  -s is consumed by routing; we
                // don't re-send it because the server is already this session.
                let mut server_cmd = String::from("detach-client");
                // CLI invocations have no "current attached client" to detach,
                // so we silently promote a flag-less `psmux detach-client` to
                // `-a` (detach all). With `-t` specified we leave it alone so
                // the server force-detaches just that target.
                let effective_all = detach_all || (t_target.is_none() && shell_cmd.is_none());
                // Shared server mode (#798 round 26): one server holds every
                // session, and its `-a` reaches the clients of all of them
                // (tmux: every client of the server). So `-s` (and the flag
                // less promotion above, which means this session's clients)
                // goes as `-s`, and the server detaches that session's clients
                // only. A bare `-a` keeps the most recently active client of
                // the server, as tmux's cmd_find_client does with no -t.
                let shared = crate::server::shared::resolve_for_this_process()
                    == Ok(crate::server::shared::ServerMode::Shared);
                let mut t_target = t_target;
                if shared && (s_target.is_some() || (!detach_all && t_target.is_none() && shell_cmd.is_none())) {
                    server_cmd.push_str(" -s ");
                    server_cmd.push_str(&crate::util::quote_arg(&session_for_routing));
                } else if shared && detach_all {
                    server_cmd.push_str(" -a");
                    if t_target.is_none() {
                        t_target = best_client_name(l_socket_name.as_deref());
                    }
                } else if effective_all { server_cmd.push_str(" -a"); }
                if kill_parent { server_cmd.push_str(" -P"); }
                if let Some(t) = &t_target {
                    // `-t` names a CLIENT (a tty like /dev/pts/2, or %id). An
                    // unknown one must be refused, not silently ignored: tmux
                    // answers `can't find client: X` with rc 1, and before #565
                    // stopped stripping this flag the command was promoted to
                    // `-a`, so it always did SOMETHING. Without this check the
                    // flag's new correctness would come at the cost of a silent
                    // no-op, which is worse than either behaviour.
                    //
                    // Clients are listed by tty, and `%3` names /dev/pts/3.
                    let wanted = match t.strip_prefix('%') {
                        Some(n) if n.chars().all(|c| c.is_ascii_digit()) => format!("/dev/pts/{}", n),
                        _ => t.clone(),
                    };
                    // Without -s, go to the session the client is attached to:
                    // a client name is unique across the namespace now (#724),
                    // the way a tmux tty is unique across its one server.
                    if s_target.is_none() {
                        if let Some(sess) = session_holding_client(l_socket_name.as_deref(), &wanted) {
                            env::set_var("PSMUX_TARGET_SESSION", &sess);
                        }
                    }
                    let names = format!("list-clients -F {}\n", crate::util::quote_arg("#{client_name}"));
                    if let Ok(listing) = send_control_with_response(names) {
                        let known = listing
                            .lines()
                            .any(|tty| crate::cli::client_spec_matches(tty.trim(), &wanted));
                        if !known {
                            eprintln!("psmux: can't find client: {}", t);
                            std::process::exit(1);
                        }
                    }
                    // Quote the value so tty paths with slashes survive arg parsing.
                    server_cmd.push_str(&format!(" -t {}", crate::util::quote_arg(t)));
                }
                if let Some(c) = &shell_cmd {
                    // -E is documented but currently a no-op (we do not exec
                    // arbitrary shell commands on the server's behalf).
                    server_cmd.push_str(&format!(" -E {}", crate::util::quote_arg(c)));
                }
                server_cmd.push('\n');

                // If the target session has no port file, fall through with a
                // friendly message (matches kill-session behavior).
                if send_control(server_cmd).is_err() {
                    eprintln!("psmux: no session '{}'", session_for_routing);
                    std::process::exit(1);
                }
                return Ok(());
            }
            // kill-session - Kill a session
            "kill-session" | "kill-ses" => {
                let mut target: Option<String> = None;
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                // Resolve $N session IDs via parse_target
                                let resolved = crate::cli::parse_target(t)
                                    .session
                                    .unwrap_or_else(|| t.to_string());
                                // Apply -L namespace prefix for port file lookup.
                                // A `$N` id resolves to the on disk name, which
                                // already carries the prefix, so do not add it
                                // twice: `-L ns kill-session -t $N` used to look
                                // for `ns__ns__name`, find nothing, and exit 0.
                                let namespaced = crate::session::namespaced_session_base(l_socket_name.as_deref(), &resolved);
                                target = Some(namespaced);
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                let session_name = target.clone().unwrap_or_else(|| {
                    env::var("PSMUX_TARGET_SESSION").unwrap_or_else(|_| {
                        // Apply -L namespace prefix to default
                        if let Some(ref l) = l_socket_name {
                            format!("{}__{}", l, "default")
                        } else {
                            "default".to_string()
                        }
                    })
                });
                if let Some(ref t) = target {
                    env::set_var("PSMUX_TARGET_SESSION", t);
                }
                // Send the kill, then VERIFY the session is actually gone,
                // retrying within a deadline. psmux's loopback IPC intermittently
                // drops or defers a single command, so a one-shot send is not
                // reliable. Crucially, a mere timeout must NOT be treated as
                // "server dead" — that used to delete a live-but-busy server's
                // port file, orphaning it and triggering relaunch storms.
                let port_path = crate::paths::port_file(&session_name);
                // tmux: `kill-session -t NAME` on a name that is not a session
                // is `can't find session: NAME` at exit 1. This arm used to read
                // "no port file" as "already gone" and return success, so a
                // misspelt name, or a script killing a session it never
                // created, reported OK for a kill that did nothing.
                let shown = l_socket_name
                    .as_deref()
                    .and_then(|l| session_name.strip_prefix(&format!("{}__", l)))
                    .unwrap_or(&session_name)
                    .to_string();
                // `-t =REPRO-CASE` must never kill `repro-case` (issue #774).
                if !std::path::Path::new(&port_path).exists()
                    || crate::session::registry_case_variant(&session_name).is_some()
                {
                    eprintln!("psmux: can't find session: {}", shown);
                    std::process::exit(1);
                }
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                let was_alive = probe_session_alive(&session_name);
                if !was_alive && crate::session::registry_pid_anchor_alive(&session_name) != Some(true) {
                    // A registry with nobody behind it: the server went away and
                    // left its files. Reap them so the next `ls` does not stall
                    // on them, and tell the caller the truth, which is that
                    // there was no such session to kill.
                    crate::session::remove_session_registry(&session_name);
                    eprintln!("psmux: can't find session: {}", shown);
                    std::process::exit(1);
                }
                // tmux's other flags (cmd-kill-session.c, `aCgf:t:`): -f needs
                // -a and no -C, -C clears alerts, and -a ends every session
                // but the target. This arm read only -t, so `kill-session -a
                // -t B` ended B and kept the rest. The target's own server
                // does -a and -C and answers once it is done.
                {
                    let own: Vec<&str> = cmd_args[1..].iter().map(|s| s.as_str()).collect();
                    let filter = crate::commands::own_flag_value("kill-session", &own, 'f');
                    let flag_a = crate::commands::own_flag_set("kill-session", &own, 'a');
                    let flag_c = crate::commands::own_flag_set("kill-session", &own, 'C');
                    if filter.is_some() && (!flag_a || flag_c) {
                        eprintln!("psmux: -f only valid with -a");
                        std::process::exit(1);
                    }
                    if flag_a || flag_c {
                        let mut line = if flag_c { "kill-session -C".to_string() } else { "kill-session -a".to_string() };
                        if let (false, Some(f)) = (flag_c, filter) {
                            line.push_str(&format!(" -f {}", crate::util::quote_arg(f)));
                        }
                        line.push('\n');
                        env::set_var("PSMUX_TARGET_SESSION", &session_name);
                        let resp = crate::session::send_control_with_response_wait(line)?;
                        if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                            eprintln!("psmux: {}", msg.trim_end());
                            std::process::exit(1);
                        }
                        return Ok(());
                    }
                }
                let mut gone = !was_alive;
                let mut refused = false;
                // The server's own process, pinned by a handle opened while the
                // `.pid` anchor still names it, so the wait below ends the moment
                // it exits. It used to be a fixed 150 ms sleep before the first
                // look, which was most of what kill-session cost: 300 ms from the
                // command to the server gone, of which the server's own teardown
                // is about 60 (measured 2026-10-21, tests/test_creation_latency_gate
                // kill-session row 248 ms flat across every run on record).
                let server_exit = if was_alive { kill_session_exit_waiter(&port_path) } else { None };
                // #798: "kill-session -g" only under the shared switch with -g given.
                let kill_line = crate::server::shared::cli_kill_session_line(&cmd_args[1..]);
                while !gone {
                    match send_control(kill_line.to_string()) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => { refused = true; break; }
                        Err(_) => {} // busy/timeout — keep trying until the deadline
                    }
                    match server_exit {
                        // A session that hands its joined panes to another
                        // session keeps its server; that times out here and the
                        // probe below sees the registry gone, as before.
                        Some(ref w) => { w.wait(150); }
                        None => std::thread::sleep(Duration::from_millis(150)),
                    }
                    if !probe_session_alive(&session_name) { gone = true; break; }
                    if std::time::Instant::now() >= deadline { break; }
                }
                if gone || refused {
                    // Server is down (killed or actively refused) → remove the
                    // now-stale port file. (Idempotent: the server also removes
                    // its own on a clean exit.)
                    let _ = std::fs::remove_file(&port_path);
                    return Ok(());
                }
                // Still alive after the deadline → genuine failure. Exit non-zero
                // so scripts (and the watchdog) can trust $? instead of seeing a
                // false success on a command that silently did nothing.
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("kill-session: session '{}' still present after 5s", session_name),
                ));
            }
            // has-session - Check if session exists (for scripting)
            "has-session" | "has" => {
                // Get target from env (set from -t flag) or from remaining args
                let target = env::var("PSMUX_TARGET_SESSION").unwrap_or_else(|_| {
                    // Try to get session name from cmd_args
                    let mut t = "default".to_string();
                    let mut i = 1;
                    while i < cmd_args.len() {
                        if cmd_args[i].as_str() == "-t" {
                            if let Some(v) = cmd_args.get(i + 1) {
                                // Strip leading '=' prefix (tmux exact-match semantics)
                                t = v.strip_prefix('=').unwrap_or(v).to_string();
                            }
                            i += 1;
                        } else if !cmd_args[i].starts_with('-') {
                            let raw = &cmd_args[i];
                            t = raw.strip_prefix('=').unwrap_or(raw).to_string();
                            break;
                        }
                        i += 1;
                    }
                    // Apply -L namespace prefix for port file lookup
                    if let Some(ref l) = l_socket_name {
                        format!("{}__{}", l, t)
                    } else {
                        t
                    }
                });
                // Warm (standby) sessions are internal-only — treat as non-existent
                if crate::session::is_warm_session(&target) {
                    std::process::exit(1);
                }
                // A name spelled differently from the stored session is not
                // that session (issue #774, tmux strcmp).
                if crate::session::registry_case_variant(&target).is_some() {
                    eprintln!(
                        "psmux: can't find session: {}",
                        crate::session::display_session_name(l_socket_name.as_deref(), &target)
                    );
                    std::process::exit(1);
                }
                let path = crate::paths::port_file(&target);
                if let Ok(port_str) = std::fs::read_to_string(&path) {
                    if let Ok(port) = port_str.trim().parse::<u16>() {
                        let addr = format!("127.0.0.1:{}", port);
                        // Actually authenticate and query the server to ensure it's healthy
                        let session_key = read_session_key(&target).unwrap_or_default();
                        let conn = std::net::TcpStream::connect_timeout(
                            &addr.parse().unwrap(),
                            Duration::from_millis(500)
                        );
                        // Only prune a session that ACTIVELY refused (truly dead);
                        // a timeout means busy-but-alive and must not be deleted.
                        let refused = matches!(&conn, Err(e) if e.kind() == io::ErrorKind::ConnectionRefused);
                        if let Ok(mut s) = conn {
                            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
                            let _ = write!(s, "AUTH {}\n", session_key);
                            let _ = write!(s, "session-info\n");
                            let _ = s.flush();
                            let mut buf = [0u8; 256];
                            if let Ok(n) = std::io::Read::read(&mut s, &mut buf) {
                                if n > 0 {
                                    let resp = String::from_utf8_lossy(&buf[..n]);
                                    if resp.contains("OK") {
                                        std::process::exit(0);
                                    }
                                }
                            }
                            // Fallback: connection succeeded so session likely exists
                            std::process::exit(0);
                        } else if refused
                            || crate::session::registry_pid_anchor_alive(&target) == Some(false)
                        {
                            // Truly dead: it either refused outright, or its PID
                            // anchor names a process that is gone (a dead loopback
                            // port can time out rather than refuse on Windows).
                            // Reap the WHOLE set: dropping the `.port` alone would
                            // strand its siblings where no sweep can reach them (#530).
                            crate::session::remove_session_registry(&target);
                        }
                        // Anything else (a plain timeout against a live server that
                        // was merely slow to accept) exits 1 without touching the
                        // registry: has-session is a predicate, not a reaper (#622).
                    }
                }
                // tmux says which session it could not find (cmd-find.c) for a
                // -t that names one; with no -t its error is about the server.
                if explicit_session_target {
                    eprintln!(
                        "psmux: can't find session: {}",
                        crate::session::display_session_name(l_socket_name.as_deref(), &target)
                    );
                }
                std::process::exit(1);
            }
            // rename-session - Rename a session
            "rename-session" | "rename" => {
                // The operand read the way tmux's getopt reads it, so a name
                // after `--` (`rename-session -- -x=foo`) is the name rather
                // than skipped as a flag (issue #795).
                let operand_args: Vec<&str> = cmd_args[1..].iter().map(|s| s.as_str()).collect();
                let new_name = crate::cli::first_operand("rename-session", &operand_args).map(str::to_string);
                if let Some(name) = new_name {
                    // tmux refuses a rename onto an existing session with
                    // `duplicate session: NAME` at exit 1. psmux wrote over the
                    // other session's registry and orphaned it, also for a name
                    // that differs only in case (issue #774).
                    if let Some(msg) = crate::session::reserved_session_name_error(l_socket_name.as_deref(), &name) {
                        eprintln!("{}", msg);
                        std::process::exit(1);
                    }
                    if let Ok(current) = env::var("PSMUX_TARGET_SESSION") {
                        // The base the renamed session gets (discussion #844).
                        let new_base = crate::session::session_name_base(l_socket_name.as_deref(), &name);
                        if crate::session::rename_blocker(&current, &new_base).is_some() {
                            eprintln!("duplicate session: {}", name);
                            std::process::exit(1);
                        }
                    }
                    send_control(format!("rename-session -- {}\n", crate::util::quote_arg(&name)))?;
                }
                return Ok(());
            }
            // swap-pane - Swap panes
            "swap-pane" | "swapp" => {
                let mut cmd = "swap-pane".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-D" => { cmd.push_str(" -D"); }
                        "-U" => { cmd.push_str(" -U"); }
                        "-d" => { cmd.push_str(" -d"); }
                        "-s" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -s {}", t));
                                i += 1;
                            }
                        }
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                // A -s / -t that names no pane is tmux's "can't find pane: X"
                // at exit 1, not a silent success (#689).
                let resp = send_control_with_response(cmd)?;
                if let Some(msg) = resp.strip_prefix("ERROR: ") {
                    eprintln!("psmux: {}", msg.trim_end());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // resize-pane - Resize a pane
            "resize-pane" | "resizep" => {
                let mut cmd = "resize-pane".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-D" => { cmd.push_str(" -D"); }
                        "-U" => { cmd.push_str(" -U"); }
                        "-L" => { cmd.push_str(" -L"); }
                        "-R" => { cmd.push_str(" -R"); }
                        "-Z" => { cmd.push_str(" -Z"); }
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        "-x" => {
                            if let Some(v) = cmd_args.get(i + 1) {
                                if v.trim_end_matches('%').parse::<i32>().is_err() {
                                    eprintln!("psmux: resize-pane: -x value must be a number, got '{}'", v);
                                    std::process::exit(1);
                                }
                                cmd.push_str(&format!(" -x {}", v));
                                i += 1;
                            }
                        }
                        "-y" => {
                            if let Some(v) = cmd_args.get(i + 1) {
                                if v.trim_end_matches('%').parse::<i32>().is_err() {
                                    eprintln!("psmux: resize-pane: -y value must be a number, got '{}'", v);
                                    std::process::exit(1);
                                }
                                cmd.push_str(&format!(" -y {}", v));
                                i += 1;
                            }
                        }
                        s if s.parse::<i32>().is_ok() => {
                            cmd.push_str(&format!(" {}", s));
                        }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                send_control(cmd)?;
                return Ok(());
            }
            // paste-buffer - Paste buffer into pane
            "paste-buffer" | "pasteb" => {
                let mut cmd = "paste-buffer".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        "-b" => {
                            if let Some(b) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -b {}", b));
                                i += 1;
                            }
                        }
                        // Issue #684: -s and -r were dropped here, so a
                        // separator asked for on the CLI never reached the
                        // server that now honours it.
                        "-s" => {
                            if let Some(s) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -s {}", s));
                                i += 1;
                            }
                        }
                        "-d" => { cmd.push_str(" -d"); }
                        "-p" => { cmd.push_str(" -p"); }
                        "-r" => { cmd.push_str(" -r"); }
                        "-S" => { cmd.push_str(" -S"); }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                // Issue #264: paste-buffer -b <missing> must error (matching
                // real tmux's "no buffer <name>"), so read the server's
                // response instead of firing-and-forgetting.
                let resp = send_control_with_response(cmd)?;
                if let Some(msg) = resp.strip_prefix("ERROR: ") {
                    eprintln!("psmux: {}", msg.trim_end());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // set-buffer - Set buffer contents
            "set-buffer" | "setb" => {
                // The parser every route shares: `-n` renames, a bundled
                // `-ab NAME` keeps its `-a`, and `-t` names a client, not data.
                let mut set = match crate::commands::parse_set_buffer_args(&cmd_args[1..]) {
                    Ok(Some(set)) => set,
                    // Empty data changes nothing (cmd-set-buffer.c:110).
                    Ok(None) => return Ok(()),
                    Err(msg) => {
                        eprintln!("psmux: {}", msg);
                        std::process::exit(1);
                    }
                };
                // The -t came off the line with the routing scan, which finds
                // it anywhere on the line (`set-buffer -b b data -t s` too).
                // Send it on, so the server can refuse another session's.
                if set.target.is_none() && set_buffer_own_target {
                    set.target = target_position.and_then(|position| args.get(position + 1)).cloned();
                }
                if set.clipboard && set.new_name.is_none() {
                    crate::clipboard::copy_to_system_clipboard_for_command(&set.content);
                }
                // A rename can fail ("unknown buffer: X", "no buffer"), and
                // tmux reports it with exit 1.
                let resp = send_control_with_response(crate::commands::set_buffer_wire_line(&set))?;
                if let Some(msg) = resp.strip_prefix("ERROR: ") {
                    eprintln!("psmux: {}", msg.trim_end());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // list-buffers - List paste buffers
            "list-buffers" | "lsb" => {
                let mut format_str: Option<String> = None;
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-F" => {
                            if let Some(f) = cmd_args.get(i + 1) {
                                format_str = Some(f.to_string());
                                i += 1;
                            }
                        }
                        s if s.starts_with("-F") && s.len() > 2 => {
                            format_str = Some(s[2..].to_string());
                        }
                        "-t" => { i += 1; } // skip target
                        _ => {}
                    }
                    i += 1;
                }
                let cmd = if let Some(fmt) = format_str {
                    format!("list-buffers -F {}\n", fmt)
                } else {
                    "list-buffers\n".to_string()
                };
                let resp = send_control_with_response(cmd)?;
                print!("{}", resp);
                return Ok(());
            }
            // show-buffer - Show buffer contents
            "show-buffer" | "showb" => {
                let mut buffer_name: Option<String> = None;
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-b" => {
                            if let Some(b) = cmd_args.get(i + 1) {
                                buffer_name = Some(b.to_string());
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                let mut cmd = "show-buffer".to_string();
                if let Some(ref b) = buffer_name { cmd.push_str(&format!(" -b {}", b)); }
                cmd.push('\n');
                let resp = send_control_with_response(cmd)?;
                exit_on_missing_buffer(&resp, buffer_name.as_deref());
                print!("{}", buffer_from_show_reply(&resp));
                return Ok(());
            }
            // delete-buffer - Delete a paste buffer
            "delete-buffer" | "deleteb" => {
                let mut buffer_name: Option<String> = None;
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-b" => {
                            if let Some(b) = cmd_args.get(i + 1) {
                                buffer_name = Some(b.to_string());
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                let mut cmd = "delete-buffer".to_string();
                if let Some(b) = buffer_name { cmd.push_str(&format!(" -b {}", b)); }
                cmd.push('\n');
                // An unknown -b name is an error (cmd-set-buffer.c:73).
                let resp = send_control_with_response(cmd)?;
                if let Some(msg) = resp.strip_prefix("ERROR: ") {
                    eprintln!("psmux: {}", msg.trim_end());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // display-message - Display a message
            "display-message" | "display" => {
                // A target containing "::" is always malformed (a valid target is
                // session:window.pane with single colons), so reject it with a
                // nonzero exit rather than silently resolving to the active session.
                if let Ok(full) = std::env::var("PSMUX_TARGET_FULL") {
                    if full.contains("::") {
                        eprintln!("psmux: bad target: {}", full);
                        std::process::exit(1);
                    }
                }
                // Every tmux flag (`aCc:d:lINpt:F:v`) is parsed as a flag and
                // an unknown one is refused ("unknown flag -x", rc 1) rather
                // than printed as message text; `display -p -- -x` is the way
                // to print one (#795 follow up).
                let parsed = match crate::cli::parse_display_message_args(&cmd_args[1..]) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        eprintln!("psmux: display-message: {}", error);
                        std::process::exit(1);
                    }
                };
                let target = parsed.target.clone();
                let client = parsed.client.clone();
                // `-a` and `-v` print to the caller, so the reply is awaited
                // the same way `-p` is.
                let print_to_stdout = parsed.print || parsed.list_all || parsed.verbose;
                let duration_ms: Option<u64> = parsed.delay.as_deref().and_then(|d| d.parse::<u64>().ok());
                let msg = parsed.template().unwrap_or_default();
                let mut cmd = "display-message".to_string();
                if let Some(ref c) = client {
                    // With no target, the format describes the named client's
                    // own session, so ask the server that holds the client.
                    // psmux runs one server per session; tmux has one server
                    // and finds the session through the client.
                    let untargeted = target.is_none()
                        && !explicit_session_target
                        && std::env::var("PSMUX_TARGET_FULL").is_err();
                    if untargeted {
                        if let Some(session) = session_holding_client(l_socket_name.as_deref(), c) {
                            env::set_var("PSMUX_TARGET_SESSION", session);
                        }
                    }
                    cmd.push_str(&format!(" -c {}", crate::util::quote_arg(c)));
                }
                if let Some(t) = target { cmd.push_str(&format!(" -t {}", t)); }
                if parsed.print { cmd.push_str(" -p"); }
                if let Some(d) = duration_ms { cmd.push_str(&format!(" -d {}", d)); }
                for (on, flag) in [
                    (parsed.list_all, " -a"),
                    (parsed.no_freeze, " -C"),
                    (parsed.literal, " -l"),
                    (parsed.ignore_keys, " -N"),
                    (parsed.verbose, " -v"),
                ] {
                    if on { cmd.push_str(flag); }
                }
                // Quote the message to preserve literal whitespace (tabs etc)
                // that would otherwise be split by the server's command parser.
                // `--` first, so a message that starts with `-` reaches the
                // server as the message and not as a flag (issue #795).
                if msg.is_empty() {
                    cmd.push_str(&format!(" {}", crate::util::quote_arg(&msg)));
                } else {
                    cmd.push_str(&format!(" -- {}", crate::util::quote_arg(&msg)));
                }
                cmd.push('\n');
                if print_to_stdout {
                    let resp = send_control_with_response(cmd)?;
                    // Issue #627: an unresolvable -t makes the server answer
                    // "ERROR: can't find window: X" instead of the expanded
                    // format. Printing that reply verbatim on STDOUT at exit 0
                    // handed every script a diagnostic it could not tell from a
                    // real value, and left the shell believing the command had
                    // succeeded. Route it to stderr with the same "psmux: "
                    // prefix the client's own target errors use, and exit 1.
                    // Only the server's own target error counts (#865): a
                    // message that merely starts with "ERROR" is output, as
                    // in tmux.
                    if let Some(e) = crate::cli::display_reply_error(&resp, &msg, parsed.literal) {
                        eprintln!("psmux: {}", e);
                        std::process::exit(1);
                    }
                    print!("{}", resp);
                } else {
                    send_control(cmd)?;
                }
                return Ok(());
            }
            // run-shell - Run a shell command
            "run-shell" | "run" => {
                // `-b` and `-d delay` (cmd-run-shell.c:47); the rest is the
                // shell command.
                let parsed = match crate::commands::parse_run_shell_args(&cmd_args[1..]) {
                    Ok(parsed) => parsed,
                    Err(e) => {
                        eprintln!("psmux: {}", e);
                        std::process::exit(1);
                    }
                };
                let shell_cmd = parsed.command.join(" ");
                if shell_cmd.trim().is_empty() && parsed.delay.is_none() {
                    eprintln!("usage: run-shell [-b] [-d delay] shell-command");
                    std::process::exit(1);
                }
                let line = crate::commands::cli_run_shell_server_line(
                    parsed.background, parsed.delay, parsed.cwd.as_deref(), &shell_cmd);
                let cwd = env::current_dir()?;
                match crate::session::send_run_shell_with_response(&line, &cwd)? {
                    crate::session::RunShellRoute::Native(reply) => {
                        write_shell_output(io::stdout(), -11, &reply.stdout)?;
                        write_shell_output(io::stderr(), -12, &reply.stderr)?;
                        std::process::exit(reply.code);
                    }
                    // No server, or one from an older psmux: nothing was sent,
                    // so do exactly what psmux did before the native reply.
                    crate::session::RunShellRoute::Legacy => {
                        return run_shell_legacy_cli(&parsed, &shell_cmd);
                    }
                }
            }
            // respawn-pane - Restart the pane's process
            "respawn-pane" | "respawnp" | "resp" => {
                let mut cmd = "respawn-pane".to_string();
                // The respawned process gets this client's PATH (#829).
                if let Some(kv) = crate::cli::client_path_env_value(&cmd_args, std::env::var_os("PATH").as_deref()) {
                    cmd.push_str(&format!(" -e {}", crate::util::quote_arg(&kv)));
                }
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-k" => { cmd.push_str(" -k"); }
                        "-c" => {
                            if let Some(d) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -c {}", crate::util::quote_arg_if_needed(d)));
                                i += 1;
                            }
                        }
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        // The shell-command operand is opaque and must reach
                        // the server as ONE token: the server re-tokenizes the
                        // wire line, so an unquoted `respawn-pane -k "cmd with
                        // args"` arrived as several arguments and only its
                        // first word was taken as the command (#580, same
                        // shape as the #563 pipe-pane fix). Tokens of a `--`
                        // argv tail keep their own boundaries because each is
                        // quoted separately.
                        s => { cmd.push_str(&format!(" {}", crate::util::quote_arg_if_needed(s))); }
                    }
                    i += 1;
                }
                cmd.push('\n');
                // The server answers "ERROR: respawn pane failed: <cause>" when
                // it refuses (tmux cmd-respawn-pane.c: cmdq_error + exit 1).
                // Fire-and-forget here reported rc 0 with no output for a
                // refusal, which is exactly how the server-killing bug stayed
                // invisible to callers.
                let resp = send_control_with_response(cmd)?;
                if resp.trim_start().starts_with("ERROR") {
                    eprintln!("psmux: {}", resp.trim_start().trim_start_matches("ERROR:").trim());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // last-window - Select last used window
            "last-window" | "last" => {
                // tmux: `no last window` at exit 1 (cmd-select-window.c:118).
                // Fire and forget here exited 0 with nothing to go back to.
                let resp = send_control_with_response("last-window\n".to_string())?;
                if resp.trim_start().starts_with("ERROR") {
                    eprintln!("psmux: {}", resp.trim_start().trim_start_matches("ERROR:").trim());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // last-pane - Select last used pane
            "last-pane" | "lastp" => {
                // tmux errors "no last pane" at exit 1 when the window has
                // none (cmd-select-pane.c:176); psmux exited 0 in silence
                // (#693 item 5).
                // -d / -e toggle the last pane's input (tmux's last-pane
                // shares cmd_select_pane_exec with select-pane -l), so they
                // and -t travel with the command; they used to be dropped,
                // which made `last-pane -d` SELECT the last pane.
                // A plain `last-pane -t` keeps acting on the current window as
                // it always has here; only the toggle carries its -t.
                let mut cmd = "last-pane".to_string();
                let expanded = crate::cli::expand_flag_clusters("last-pane", &cmd_args[1..]);
                let toggle = expanded.iter().any(|a| a == "-d" || a == "-e");
                let mut i = 0;
                while i < expanded.len() {
                    match expanded[i].as_str() {
                        "-t" => {
                            if let Some(t) = expanded.get(i + 1) {
                                if toggle {
                                    cmd.push_str(&format!(" -t {}", t));
                                }
                                i += 1;
                            }
                        }
                        "-d" => cmd.push_str(" -d"),
                        "-e" => cmd.push_str(" -e"),
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                let resp = send_control_with_response(cmd)?;
                if resp.trim_start().starts_with("ERROR") {
                    eprintln!("psmux: {}", resp.trim_start().trim_start_matches("ERROR:").trim());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // next-window - Move to next window
            "next-window" | "next" => {
                send_control("next-window\n".to_string())?;
                return Ok(());
            }
            // previous-window - Move to previous window
            "previous-window" | "prev" => {
                send_control("previous-window\n".to_string())?;
                return Ok(());
            }
            // rotate-window - Rotate panes in window
            "rotate-window" | "rotatew" => {
                let mut cmd = "rotate-window".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-D" => { cmd.push_str(" -D"); }
                        "-U" => { cmd.push_str(" -U"); }
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                send_control(cmd)?;
                return Ok(());
            }
            // display-panes - Show pane numbers
            "display-panes" | "displayp" => {
                send_control("display-panes\n".to_string())?;
                return Ok(());
            }
            // break-pane - Break pane out to a new window.
            // Forwards tmux's whole flag set (cmd-break-pane.c:37,
            // "abdPF:n:s:t:"). -s, -n, -a, -b, -P and -F used to be dropped
            // here, so `break-pane -s other:0.2` reached the server as a bare
            // `break-pane` and broke the ACTIVE pane instead (#689).
            "break-pane" | "breakp" => {
                let mut cmd = "break-pane".to_string();
                let mut print = false;
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-d" => { cmd.push_str(" -d"); }
                        "-a" => { cmd.push_str(" -a"); }
                        "-b" => { cmd.push_str(" -b"); }
                        "-P" => { cmd.push_str(" -P"); print = true; }
                        flag @ ("-t" | "-s" | "-n" | "-F") => {
                            if let Some(v) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" {} {}", flag, crate::util::quote_arg_if_needed(v)));
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                // -P prints where the pane landed, and a refused break (bad -s,
                // `index in use: N`, `can't specify pane here`) must exit 1
                // with tmux's message instead of silently succeeding.
                let resp = send_control_with_response(cmd)?;
                if let Some(msg) = resp.strip_prefix("ERROR: ") {
                    eprintln!("psmux: {}", msg.trim_end());
                    std::process::exit(1);
                }
                if print { print!("{}", resp); }
                return Ok(());
            }
            // join-pane - Join a pane to another window (or across sessions)
            "join-pane" | "joinp" | "move-pane" | "movep" => {
                // Parse args to detect cross-session scenario
                // Note: -t is stripped from cmd_args by the global handler above,
                // but preserved in PSMUX_TARGET_FULL env var.
                let mut source_spec = String::new();
                let mut horizontal = false;
                let mut detach = false;
                let mut before = false;
                let mut size_arg: Option<String> = None;
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-h" => horizontal = true,
                        "-v" => {} // vertical is default
                        // -d must be FORWARDED, not swallowed: it is the server
                        // that decides whether to select the destination window
                        // (cmd-join-pane.c:515). Dropping it here is why
                        // join-pane -d switched anyway (#689).
                        "-d" => detach = true,
                        // -b is forwarded for the same reason (#725).
                        "-b" => before = true,
                        // -l size / -p percentage: forwarded, the server sizes
                        // the joined pane (layout_get_tiled_cell).
                        "-l" | "-p" => {
                            if let Some(v) = cmd_args.get(i + 1) {
                                size_arg = Some(format!(" {} {}", cmd_args[i], v));
                                i += 1;
                            }
                        }
                        "-s" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                source_spec = t.to_string();
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                // Get -t from the saved env var (global handler stripped it from cmd_args)
                let target_spec = std::env::var("PSMUX_TARGET_FULL").unwrap_or_default();
                // Check if source and target reference different sessions
                // Session halves are compared as registry identities: the routed
                // session (PSMUX_TARGET_SESSION) is the on disk `<ns>__name`
                // under -L while a typed `sess:1` carries the short name, so a
                // raw string compare sent every same session move down the
                // cross session path, which then looked for a server named by
                // the bare name and failed. Normalising both sides also gives
                // the genuine cross session path names it can resolve.
                let session_half = |spec: &str| -> String {
                    let Some((s, _)) = spec.split_once(':') else { return String::new() };
                    let s = crate::cli::strip_exact_match_prefix(s);
                    if s.is_empty() { return String::new(); }
                    let s = match s.strip_prefix('$').and_then(|n| n.parse::<usize>().ok()) {
                        Some(id) => crate::session::resolve_session_by_id(id).unwrap_or_else(|| s.to_string()),
                        None => s.to_string(),
                    };
                    crate::session::namespaced_session_base(l_socket_name.as_deref(), &s)
                };
                let src_session = session_half(&source_spec);
                let tgt_session = session_half(&target_spec);
                let current_session = std::env::var("PSMUX_TARGET_SESSION")
                    .or_else(|_| std::env::var("PSMUX_SESSION"))
                    .map(|s| crate::session::namespaced_session_base(l_socket_name.as_deref(), &s))
                    .unwrap_or_default();
                let effective_src = if src_session.is_empty() { current_session.clone() } else { src_session.clone() };
                let effective_tgt = if tgt_session.is_empty() { current_session.clone() } else { tgt_session.clone() };
                // tmux parity: require at least one of -s or -t. Reject empty invocation.
                if source_spec.is_empty() && target_spec.is_empty() {
                    eprintln!("psmux: usage: join-pane [-bdhv] [-l size | -p percentage] [-s src-pane] [-t dst-pane]");
                    std::process::exit(1);
                }
                // tmux parity: src and target panes must be in different windows.
                // Detect same-session same-window case and reject (matches tmux's
                // "source and target panes must be different" error).
                let src_after_colon_check = if source_spec.contains(':') {
                    source_spec.split(':').nth(1).unwrap_or("")
                } else { source_spec.as_str() };
                let tgt_after_colon_check = if target_spec.contains(':') {
                    target_spec.split(':').nth(1).unwrap_or("")
                } else { target_spec.as_str() };
                let same_session = !effective_src.is_empty()
                    && crate::session::same_session_identity(l_socket_name.as_deref(), &effective_src, &effective_tgt);
                // move-pane may stay in its window ("like join-pane but allows
                // the same window"); the server refuses the same pane.
                let move_pane = matches!(cmd, "move-pane" | "movep");
                if same_session && !move_pane && !src_after_colon_check.is_empty() && !tgt_after_colon_check.is_empty() {
                    // Prefix with ':' so parse_target reads "0.2" as window=0,pane=2
                    // (a bare "0.2" is otherwise read as session="0", pane=2).
                    let sp_chk = crate::cli::parse_target(&format!(":{}", src_after_colon_check));
                    let tp_chk = crate::cli::parse_target(&format!(":{}", tgt_after_colon_check));
                    if let (Some(sw), Some(tw)) = (sp_chk.window, tp_chk.window) {
                        if sw == tw {
                            eprintln!("psmux: can't join a pane to its own window");
                            std::process::exit(1);
                        }
                    }
                }
                // #798 round 23: two sessions of one shared server. The server
                // moves the pane in process, so the line goes to it as for one
                // session, its -s naming the source session.
                let shared_source = if !effective_src.is_empty() && !effective_tgt.is_empty()
                    && !crate::session::same_session_identity(l_socket_name.as_deref(), &effective_src, &effective_tgt)
                {
                    crate::server::shared::cli_join_in_process(l_socket_name.as_deref(), &effective_src, &effective_tgt, &source_spec)
                } else { None };
                let source_spec = shared_source.clone().unwrap_or(source_spec);
                if shared_source.is_none() && !effective_src.is_empty() && !effective_tgt.is_empty()
                    && !crate::session::same_session_identity(l_socket_name.as_deref(), &effective_src, &effective_tgt)
                {
                    // Cross-session join-pane: orchestrate via TCP. The window
                    // and pane halves travel as specs (`:1.0`, `%3`): parsed
                    // here without their colon, `1.0` read as session "1"
                    // pane 0, and the target half was dropped entirely.
                    match crate::cross_session::orchestrate_cross_session_join(
                        &effective_src,
                        &crate::cross_session::window_pane_half(&source_spec),
                        &effective_tgt,
                        &crate::cross_session::window_pane_half(&target_spec),
                        horizontal,
                    ) {
                        Ok(()) => {}
                        Err(e) => {
                            eprintln!("psmux: cross-session join-pane failed: {}", e);
                            std::process::exit(1);
                        }
                    }
                } else {
                    // Same-session join-pane: forward to server as before,
                    // under its own name: move-pane may stay in its window.
                    let mut cmd = if move_pane { "move-pane" } else { "join-pane" }.to_string();
                    if horizontal { cmd.push_str(" -h"); }
                    if detach { cmd.push_str(" -d"); }
                    if before { cmd.push_str(" -b"); }
                    if let Some(ref s) = size_arg { cmd.push_str(s); }
                    if !source_spec.is_empty() { cmd.push_str(&format!(" -s {}", source_spec)); }
                    if !target_spec.is_empty() { cmd.push_str(&format!(" -t {}", target_spec)); }
                    cmd.push('\n');
                    // The server resolves `%id` ends and answers tmux's
                    // refusals (`can't join a pane to its own window` for
                    // `-s %3 -t sess:0` when %3 is in window 0): print them
                    // at exit 1 instead of a silent exit 0.
                    let resp = send_control_with_response(cmd)?;
                    if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                        eprintln!("psmux: {}", msg.trim_end());
                        std::process::exit(1);
                    }
                }
                return Ok(());
            }
            // rename-window - Rename current window
            "rename-window" | "renamew" => {
                // The operand read the way tmux's getopt reads it: after `--`
                // a dash-leading name is the name (issue #795), and `--` on
                // the wire keeps the server from reading it as a flag.
                let operand_args: Vec<&str> = cmd_args[1..].iter().map(|s| s.as_str()).collect();
                if let Some(name) = crate::cli::first_operand("rename-window", &operand_args) {
                    // Read the reply: a -t naming no window is the server's
                    // "can't find window" (exit 1 in tmux), not a silent 0.
                    let resp = send_control_with_response(format!("rename-window -- {}\n", crate::util::quote_arg(name)))?;
                    if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                        eprintln!("psmux: {}", msg.trim_end());
                        std::process::exit(1);
                    }
                }
                return Ok(());
            }
            // zoom-pane - Toggle pane zoom
            "zoom-pane" | "resizep -Z" => {
                send_control("zoom-pane\n".to_string())?;
                return Ok(());
            }
            // source-file - Load configuration files
            "source-file" | "source" => {
                // tmux's flags `Fnqv` and `-t target`, then one or more paths
                // (cmd-source-file.c:42). Every path is read, in order; the CLI
                // used to keep only the last one.
                let mut spec = crate::config::source_spec_from_args(&cmd_args[1..]);
                if spec.paths.is_empty() {
                    eprintln!("psmux: source-file: too few arguments (need at least 1)");
                    std::process::exit(1);
                }
                let cwd = env::current_dir().unwrap_or_default();
                let home = env::var("USERPROFILE").or_else(|_| env::var("HOME")).unwrap_or_default();
                let mut failed = false;
                let mut paths = Vec::new();
                for path in std::mem::take(&mut spec.paths) {
                    // A format is expanded by the server (-F goes along).
                    if spec.format {
                        paths.push(path);
                        continue;
                    }
                    let expanded = if path.starts_with('~') { path.replacen('~', &home, 1) } else { path };
                    // Relative to this client's directory, as tmux resolves a
                    // path against the client's cwd (cmd-source-file.c:201, :218).
                    let expanded = if std::path::Path::new(&expanded).is_relative() {
                        cwd.join(&expanded).display().to_string()
                    } else {
                        expanded
                    };
                    // A glob is expanded by the server, which reports a pattern
                    // that matches nothing.
                    if expanded.contains('*') || expanded.contains('?') {
                        paths.push(expanded);
                        continue;
                    }
                    // A path that cannot be read is reported here and left out;
                    // the others are still read, and the exit status is 1, as
                    // tmux reports each one (cmd-source-file.c:221 to :236).
                    // With -q a missing path is skipped without a word.
                    match std::fs::read_to_string(&expanded) {
                        Ok(_) => paths.push(expanded),
                        Err(e) => {
                            if !spec.quiet {
                                eprintln!("psmux: {}: {}", expanded, e);
                                failed = true;
                            }
                        }
                    }
                }
                // -n: parse only. tmux runs nothing from the files
                // (cmd-source-file.c:193, cfg.c:182). psmux has no parse only
                // mode that reports a file's parse errors, so a readable file
                // is all -n checks here.
                if !spec.parse_only && !paths.is_empty() {
                    spec.paths = paths;
                    // The server answers once the files have run (#734 follow
                    // up), so this returns when their commands are done, as
                    // tmux's client does (cmd-source-file.c waits for the
                    // inserted commands before the item continues).
                    let resp = crate::session::send_control_with_response_wait(
                        format!("source-file {}\n", spec.wire()))?;
                    // The commands' output goes to stdout. A command that
                    // failed is an `ERROR:` line: its message goes to
                    // stderr and the exit status is 1, as tmux's client
                    // reports cmdq_error (issue #842).
                    let mut out = String::new();
                    for l in resp.split_inclusive('\n') {
                        match l.strip_prefix("ERROR: ") {
                            Some(msg) => {
                                eprintln!("psmux: {}", msg.trim_end());
                                failed = true;
                            }
                            None => out.push_str(l),
                        }
                    }
                    if !out.is_empty() { print!("{}", out); }
                }
                if failed { std::process::exit(1); }
                return Ok(());
            }
            // list-keys - List all key bindings
            "list-keys" | "lsk" => {
                let mut table_filter: Option<String> = None;
                let mut key_filter: Option<String> = None;
                let mut cmd = "list-keys".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-T" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                table_filter = Some(t.to_string());
                                cmd.push_str(&format!(" -T {}", t));
                                i += 1;
                            }
                        }
                        "-t" => { i += 1; } // target handled globally
                        arg if !arg.starts_with('-') => {
                            // Positional: key name to filter (the first one)
                            key_filter.get_or_insert_with(|| arg.to_string());
                            cmd.push_str(&format!(" {}", arg));
                        }
                        _ => { cmd.push_str(&format!(" {}", cmd_args[i])); }
                    }
                    i += 1;
                }
                cmd.push('\n');
                match send_control_with_response(cmd) {
                    Ok(resp) => {
                        // A table that is none: "table %s doesn't exist" at
                        // exit 1 (cmd-list-keys.c:201 at tag 3.8).
                        if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                            eprintln!("psmux: {}", msg.trim_end());
                            std::process::exit(1);
                        }
                        print!("{}", resp);
                    }
                    Err(_) => {
                        // No running server — emit built-in defaults filtered by -T and key.
                        // Real tmux supports this without a server for the prefix table.
                        let table = table_filter.as_deref().unwrap_or("prefix");
                        if table == "prefix" || table_filter.is_none() {
                            for (key, action) in crate::help::PREFIX_DEFAULTS {
                                if let Some(ref kf) = key_filter {
                                    if *key != kf.as_str() { continue; }
                                }
                                println!("bind-key -T prefix {} {}", key, action);
                            }
                        }
                        if table == "root" || table_filter.is_none() {
                            for (key, action) in crate::help::ROOT_DEFAULTS {
                                if let Some(ref kf) = key_filter {
                                    if *key != kf.as_str() { continue; }
                                }
                                println!("bind-key -T root {} {}", key, action);
                            }
                        }
                    }
                }
                return Ok(());
            }
            // bind-key - Bind a key to a command
            "bind-key" | "bind" => {
                reject_unknown_key_name(&cmd_args, "bind-key");
                reject_dangling_bound_command(&cmd_args);
                let cmd_str = crate::util::bind_key_wire_line(&cmd_args);
                // The server answers an ambiguous command name (tmux's
                // cmd_find at bind time) once the server's command-aliases
                // are applied, which this side does not know.
                match send_control_with_response(format!("{}\n", cmd_str)) {
                    Ok(resp) => {
                        if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                            eprintln!("psmux: {}", msg.trim_end());
                            std::process::exit(1);
                        }
                    },
                    Err(e) if e.to_string().contains("no session") => {
                        eprintln!("warning: no active session; bind-key will take effect when set inside a session or via config file");
                    },
                    Err(e) => return Err(e),
                }
                return Ok(());
            }
            // unbind-key - Unbind a key
            "unbind-key" | "unbind" => {
                reject_unknown_key_name(&cmd_args, "unbind-key");
                let cmd_str: String = cmd_args.iter().map(|s| s.as_str()).collect::<Vec<&str>>().join(" ");
                match send_control_with_response(format!("{}\n", cmd_str)) {
                    // A table that is none: "table %s doesn't exist" at exit 1
                    // (cmd-unbind-key.c:89-96 at tag 3.8).
                    Ok(resp) => {
                        if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                            eprintln!("psmux: {}", msg.trim_end());
                            std::process::exit(1);
                        }
                    },
                    Err(e) if e.to_string().contains("no session") => {
                        eprintln!("warning: no active session; unbind-key will take effect when set inside a session or via config file");
                    },
                    Err(e) => return Err(e),
                }
                return Ok(());
            }
            // set-option / set / set-window-option / setw - Set an option
            "set-option" | "set" | "set-window-option" | "setw" => {
                let set_args: Vec<&str> =
                    cmd_args[1..].iter().map(|arg| arg.as_str()).collect();
                let parsed_set = crate::cli::parse_set_option_args(&set_args);
                let window_command = matches!(cmd, "set-window-option" | "setw");
                if let Err(error) = parsed_set.validate(window_command) {
                    eprintln!("psmux: set-option: {}", error);
                    std::process::exit(1);
                }
                let unset =
                    parsed_set.flag_chars.contains('u') || parsed_set.flag_chars.contains('U');
                let cli_pane_scope = parsed_set.flag_chars.contains('p');
                let cli_only_if_unset = parsed_set.flag_chars.contains('o')
                    && !unset
                    && !parsed_set.flag_chars.contains('q');
                let cmd_str: String = cmd_args.iter().map(|s| {
                    let s = s.as_str();
                    // An explicitly empty argument must be re-quoted, or it
                    // collapses into the joining whitespace and the server
                    // re-splits one positional short, so `set -g @foo ""`
                    // (tmux: clear the option) silently kept the old value.
                    // parse_command_line already preserves a quoted empty
                    // token, see #177.
                    //
                    // The test is any Unicode whitespace, not just an ASCII
                    // space: the server re-splits on char::is_whitespace(), so
                    // a value whose only separators were NBSPs used to arrive
                    // unquoted, get re-split, and come back collapsed AND
                    // rewritten to ASCII spaces. Whether a value survived
                    // depended on whether it happened to contain an ASCII
                    // space (#536).
                    if s.is_empty() || s.chars().any(char::is_whitespace) || s.contains('"') || s.contains('\'') {
                        // quote_arg escapes `\` as well as `"` to match what
                        // parse_command_line decodes inside double quotes;
                        // escaping only the quote collapsed every `\\` and a
                        // trailing `\` swallowed the following args (#547).
                        // Quote-bearing values must be wire-quoted too or the
                        // re-tokenizer strips the quote chars (`a"b` -> `ab`).
                        crate::util::quote_arg(s)
                    } else {
                        s.to_string()
                    }
                }).collect::<Vec<String>>().join(" ");
                // Pane scope (#580): the server validates the option and the
                // target pane and answers "ERROR: ..." on refusal. A silent
                // fire-and-forget here would recreate the exit-0 silent no-op
                // this flag's support exists to end, so read the reply.
                // Detected in the flag region above; a "-p" in the VALUE
                // position is data, not a scope flag (#583).
                let pane_scope = cli_pane_scope;
                if pane_scope {
                    let resp = send_control_with_response(format!("{}\n", cmd_str))?;
                    if resp.trim_start().starts_with("ERROR") {
                        eprintln!("psmux: {}", resp.trim_start().trim_start_matches("ERROR:").trim());
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                // `set-option -o` without `-q`: the server answers "" when the
                // write landed and "ERROR: already set: <name>" when it
                // refused, which tmux reports on stderr at exit 1. Without
                // this the refusal was a silent exit 0 with empty output, so a
                // script seeding defaults could not tell "I set it" from "the
                // user already had it" (#619 follow up).
                if cli_only_if_unset {
                    match send_control_with_response(format!("{}\n", cmd_str)) {
                        Ok(resp) => {
                            let t = resp.trim();
                            if t.starts_with("ERROR") {
                                // tmux prints the bare cmdq_error text.
                                eprintln!("{}", t.trim_start_matches("ERROR:").trim());
                                std::process::exit(1);
                            }
                        }
                        Err(e) if e.to_string().contains("no session")
                            || e.to_string().contains("no server running") => {
                            if let Some(name) = named_target_session(parsed_set.target) {
                                eprintln!("no such session: {}", name);
                                std::process::exit(1);
                            }
                            eprintln!("warning: no active session; option will take effect when set inside a session or via config file");
                        }
                        Err(e) => return Err(e),
                    }
                    return Ok(());
                }
                // `session-info` is an event-loop barrier: its response proves
                // the preceding mutation has been applied before this CLI exits.
                match send_control_with_response(format!("{}\nsession-info\n", cmd_str)) {
                    Ok(resp) => {
                        if resp.trim_start().starts_with("ERROR") {
                            eprintln!(
                                "psmux: {}",
                                resp.trim_start().trim_start_matches("ERROR:").trim(),
                            );
                            std::process::exit(1);
                        }
                    }
                    Err(e) if e.to_string().contains("no session")
                        || e.to_string().contains("no server running") => {
                        // tmux (cmd-set-option.c): a -t naming no session is
                        // "no such session: NAME" at exit 1. Without one there
                        // is no session to set it in yet.
                        if let Some(name) = named_target_session(parsed_set.target) {
                            eprintln!("no such session: {}", name);
                            std::process::exit(1);
                        }
                        eprintln!("warning: no active session; option will take effect when set inside a session or via config file");
                    }
                    Err(e) => return Err(e),
                }
                return Ok(());
            }
            // show-options / show / show-window-options / showw - Show options
            // `show-option` / `show-window-option`: tmux resolves unambiguous
            // command-name prefixes, so the singular spellings work there and
            // tools type them (LazyVim probes `show-option -qvg ...`, #586).
            // The control-mode dispatcher already accepted them; the CLI and
            // TCP paths did not.
            "show-options" | "show" | "show-window-options" | "showw"
            | "show-option" | "show-window-option" => {
                // Issue #553: a wrong flag is refused here, and by the server
                // for the other routes.
                let words: Vec<&str> = cmd_args[1..].iter().map(|s| s.as_str()).collect();
                if let Err(error) = crate::server::show_format::ShowRequest::parse(cmd, &words) {
                    eprintln!("psmux: show-options: {}", error);
                    std::process::exit(1);
                }
                // Quoted, so a format with spaces stays one argument.
                let cmd_str = crate::util::quoted_wire_line(&cmd_args);
                let resp = send_control_with_response(format!("{}\n", cmd_str))?;
                // A refusal (e.g. show-options -p on a nonexistent pane, #580)
                // must not masquerade as an option listing at exit 0 (#559
                // family).
                if resp.trim_start().starts_with("ERROR") {
                    eprintln!("psmux: {}", resp.trim_start().trim_start_matches("ERROR:").trim());
                    std::process::exit(1);
                }
                // Claude Code's teammate pre flight reads default-shell and
                // runs teammates in process unless it looks POSIX (#1175);
                // only that query, from Claude Code itself, hears /bin/sh.
                if let Some(posix) = claude_compat::answer_for_this_client(&cmd_args, &resp) {
                    println!("{}", posix);
                    return Ok(());
                }
                print!("{}", resp);
                return Ok(());
            }
            // if-shell - Conditional execution
            "if-shell" | "if" => {
                let mut background = false;
                let mut condition: Option<String> = None;
                let mut cmd_true: Option<String> = None;
                let mut cmd_false: Option<String> = None;
                let mut format_mode = false;
                let mut target: Option<String> = None;
                let mut i = 1;
                
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-b" => { background = true; }
                        "-F" => { format_mode = true; }
                        "-t" => { i += 1; target = cmd_args.get(i).map(|s| s.to_string()); }
                        s if !s.starts_with('-') => {
                            if condition.is_none() {
                                condition = Some(s.to_string());
                            } else if cmd_true.is_none() {
                                cmd_true = Some(s.to_string());
                            } else if cmd_false.is_none() {
                                cmd_false = Some(s.to_string());
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                
                if let (Some(cond), Some(true_cmd)) = (condition, cmd_true) {
                    // tmux format expands the shell command before it runs
                    // (cmd-if-shell.c:86), against the target or, on an empty
                    // server, against no session at all. Only the server can
                    // expand, so a condition with a `#` in it goes to the
                    // server whole and runs there, as run-shell's does. This
                    // process used to run it verbatim: `if-shell 'guard
                    // #{pid}'` handed the guard the literal `#{pid}` (issue
                    // #734 follow up).
                    // `-F` with a -t goes whole to the server too (issue #793
                    // follow up): its -t is tmux's CMD_FIND_CANFAIL, which the
                    // server honours, while expanding the format here sent a
                    // targeted display-message that a missing pane refuses,
                    // and that refusal text then counted as a true condition.
                    // The -t itself was peeled off into PSMUX_TARGET_FULL (the
                    // TARGET line) before this arm ran.
                    let has_target = target.is_some()
                        || std::env::var("PSMUX_TARGET_FULL").is_ok_and(|t| !t.is_empty());
                    if (!format_mode && cond.contains('#')) || (format_mode && has_target) {
                        let mut line = String::from("if-shell");
                        if background { line.push_str(" -b"); }
                        if format_mode { line.push_str(" -F"); }
                        if let Some(t) = &target {
                            line.push_str(" -t ");
                            line.push_str(&crate::util::quote_arg(t));
                        }
                        for a in [Some(&cond), Some(&true_cmd), cmd_false.as_ref()].into_iter().flatten() {
                            line.push(' ');
                            line.push_str(&crate::util::quote_arg(a));
                        }
                        line.push('\n');
                        // Waits however long the condition and the branch take
                        // (#734 follow up). A 3 s read bound turned a slow one
                        // into "no response", and the fallback below then ran
                        // the condition and the branch a second time while the
                        // server was still on the first: a duplicate session.
                        match crate::session::send_control_with_response_wait(line) {
                            Ok(resp) => {
                                if !resp.is_empty() { print!("{}", resp); }
                                return Ok(());
                            }
                            // No server reachable: run it here unexpanded, the
                            // old behaviour, rather than not at all.
                            Err(e) => eprintln!("if-shell: {} (running without format expansion)", e),
                        }
                    }
                    // A shell condition is a job: tmux runs it in the server,
                    // with the server's environment and $TMUX (#804).
                    let job_env = if !format_mode && !["true", "1", "false", "0"].contains(&cond.as_str()) {
                        crate::commands::fetch_server_job_environment()
                    } else {
                        None
                    };
                    if background && !format_mode {
                        // -b flag: run the condition check in a background thread
                        // and dispatch the result command asynchronously (like tmux)
                        let cmd_false_bg = cmd_false.clone();
                        std::thread::spawn(move || {
                            let success = {
                                let (shell_prog, shell_args) = crate::commands::resolve_run_shell();
                                let mut c = std::process::Command::new(&shell_prog);
                                for a in &shell_args { c.arg(a); }
                                c.arg(&cond);
                                c.stdin(std::process::Stdio::null());
                                c.stdout(std::process::Stdio::null());
                                c.stderr(std::process::Stdio::null());
                                if let Some(env) = &job_env {
                                    crate::commands::apply_server_job_environment(&mut c, env);
                                }
                                { use crate::platform::HideWindowCommandExt; c.hide_window(); }
                                c.status().map(|s| s.success()).unwrap_or(false)
                            };
                            let cmd_to_run = if success { Some(true_cmd) } else { cmd_false_bg };
                            if let Some(cmd) = cmd_to_run {
                                let tcp_cmd = format!("{}\n", cmd);
                                let _ = send_control_with_response(tcp_cmd);
                            }
                        });
                        // Return immediately — condition runs in background
                        return Ok(());
                    }

                    let success = if format_mode {
                        // Expand format string via server before evaluating
                        let fmt_cmd = format!("display-message -p {}\n", crate::util::quote_arg(&cond));
                        let expanded = send_control_with_response(fmt_cmd).unwrap_or_default();
                        let expanded = expanded.trim_end_matches('\n');
                        !expanded.is_empty() && expanded != "0"
                    } else if cond == "true" || cond == "1" {
                        true
                    } else if cond == "false" || cond == "0" {
                        false
                    } else {
                        // Run shell command - suppress stdout/stderr so it doesn't leak to terminal
                        {
                            let (shell_prog, shell_args) = crate::commands::resolve_run_shell();
                            let mut c = std::process::Command::new(&shell_prog);
                            for a in &shell_args { c.arg(a); }
                            c.arg(&cond);
                            c.stdin(std::process::Stdio::null());
                            c.stdout(std::process::Stdio::null());
                            c.stderr(std::process::Stdio::null());
                            if let Some(env) = &job_env {
                                crate::commands::apply_server_job_environment(&mut c, env);
                            }
                            { use crate::platform::HideWindowCommandExt; c.hide_window(); }
                            c.status().map(|s| s.success()).unwrap_or(false)
                        }
                    };
                    
                    let cmd_to_run = if success { Some(true_cmd) } else { cmd_false };
                    
                    if let Some(cmd) = cmd_to_run {
                        // Re-quote multi-word arguments for TCP transport
                        let needs_quoting = cmd.contains(' ');
                        let tcp_cmd = if needs_quoting {
                            // The command string may contain spaces (e.g. "display-message -p hello")
                            // Send it as-is since it's already a full command line
                            format!("{}\n", cmd)
                        } else {
                            format!("{}\n", cmd)
                        };
                        // Use send_control_with_response to capture any output from the chosen command
                        // The branch may create a session (#734 follow up),
                        // which can take longer than the 3 s read bound.
                        let resp = crate::session::send_control_with_response_wait(tcp_cmd)?;
                        if !resp.is_empty() {
                            print!("{}", resp);
                        }
                    }
                }
                return Ok(());
            }
            // wait-for - Wait for a signal
            "wait-for" | "wait" => {
                let words = cmd_args.get(1..).unwrap_or(&[]);
                let (flags, at) = crate::cli::options_and_operand_start("wait-for", words);
                let lock = flags.contains('L');
                let signal = flags.contains('S');
                let unlock = flags.contains('U');
                if let Some(ch) = words.get(at) {
                    let ch = crate::util::quote_arg_if_needed(ch);
                    let ch = if ch.starts_with('-') { format!("-- {}", ch) } else { ch };
                    if signal {
                        send_control(format!("wait-for -S {}\n", ch))?;
                    } else {
                        // `wait-for ch` and a queued `-L` end only when the
                        // channel releases them, however long that takes, as
                        // a tmux client waits: the server holds the reply.
                        let flag = if lock { "-L " } else if unlock { "-U " } else { "" };
                        let resp = crate::session::send_control_with_response_wait(format!("wait-for {}{}\n", flag, ch))?;
                        if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                            eprintln!("psmux: {}", msg.trim_end());
                            std::process::exit(1);
                        }
                    }
                }
                return Ok(());
            }
            // select-layout - Select a layout for the window
            "select-layout" | "selectl" => {
                let mut layout: Option<String> = None;
                let mut next = false;
                let mut prev = false;
                let mut i = 1;
                
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-n" => { next = true; }
                        "-p" => { prev = true; }
                        "-o" => { /* last layout */ }
                        "-E" => { /* spread evenly */ }
                        "-t" => { i += 1; } // Skip target
                        s if !s.starts_with('-') => { layout = Some(s.to_string()); }
                        _ => {}
                    }
                    i += 1;
                }
                
                if next {
                    send_control("next-layout\n".to_string())?;
                } else if prev {
                    send_control("previous-layout\n".to_string())?;
                } else if let Some(l) = layout {
                    // Read the reply: a layout string that does not fit the
                    // window is tmux's error on stderr at exit 1 (#1142),
                    // where the fire and forget send exited 0 unchanged.
                    let resp = send_control_with_response(format!("select-layout {}\n", crate::util::quote_arg(&l)))?;
                    if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                        eprintln!("psmux: {}", msg.trim_end());
                        std::process::exit(1);
                    }
                } else {
                    send_control("select-layout\n".to_string())?;
                }
                return Ok(());
            }
            // move-window - Move a window
            "move-window" | "movew" => {
                let mut cmd = "move-window".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-a" => { cmd.push_str(" -a"); }
                        "-b" => { cmd.push_str(" -b"); }
                        "-r" => { cmd.push_str(" -r"); }
                        "-d" => { cmd.push_str(" -d"); }
                        "-k" => { cmd.push_str(" -k"); }
                        "-s" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -s {}", t));
                                i += 1;
                            }
                        }
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        s if !s.starts_with('-') => { cmd.push_str(&format!(" {}", s)); }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                // #602: move-window was fire-and-forget, so "index in use: 1"
                // and an unresolvable -s both exited 0 with nothing done. The
                // server now answers; surface it the way swap-window does.
                let resp = send_control_with_response(cmd)?;
                if !resp.trim().is_empty() {
                    eprint!("{}", resp);
                    std::process::exit(1);
                }
                return Ok(());
            }
            // swap-window - Swap windows
            "swap-window" | "swapw" => {
                let mut cmd = "swap-window".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-d" => { cmd.push_str(" -d"); }
                        "-s" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -s {}", t));
                                i += 1;
                            }
                        }
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        s if !s.starts_with('-') => { cmd.push_str(&format!(" {}", s)); }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                // #559: swap-window with an unresolvable -s/-t silently did
                // nothing and exited 0. The server now validates both windows
                // and answers "ERROR: can't find window" — surface it.
                let resp = send_control_with_response(cmd)?;
                if !resp.trim().is_empty() {
                    eprint!("{}", resp);
                    std::process::exit(1);
                }
                return Ok(());
            }
            // list-clients [-F format] [-f filter] [-O order] [-r] [-t session]
            "list-clients" | "lsc" => {
                // Every flag was dropped here, so `-F` never reached the server
                // and every line was the default one (issue #724).
                let mut cmd = "list-clients".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    let a = cmd_args[i].as_str();
                    match a {
                        "-F" | "-f" | "-O" => {
                            if let Some(v) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" {} {}", a, crate::util::quote_arg(v)));
                                i += 1;
                            }
                        }
                        "-r" => cmd.push_str(" -r"),
                        _ if a.len() > 2 && (a.starts_with("-F") || a.starts_with("-f") || a.starts_with("-O")) => {
                            cmd.push_str(&format!(" {} {}", &a[..2], crate::util::quote_arg(&a[2..])));
                        }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                if explicit_session_target {
                    print!("{}", send_control_with_response(cmd)?);
                } else {
                    // tmux lists the clients of EVERY session on the server.
                    // psmux runs one server per session, so ask each of them.
                    let replies = query_every_session(l_socket_name.as_deref(), &cmd);
                    if replies.is_empty() {
                        print!("{}", send_control_with_response(cmd)?);
                    }
                    for (_, text) in replies {
                        print!("{}", text);
                    }
                }
                return Ok(());
            }
            // switch-client - Switch the current client to another session
            "switch-client" | "switchc" => {
                let mut cmd = "switch-client".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-l" => { cmd.push_str(" -l"); }
                        "-n" => { cmd.push_str(" -n"); }
                        "-p" => { cmd.push_str(" -p"); }
                        "-r" => { cmd.push_str(" -r"); }
                        "-c" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -c {}", t));
                                i += 1;
                            }
                        }
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        // `-T <table>` switches the client's KEY TABLE, and
                        // tmux returns from `cmd_switch_client_exec` as soon as
                        // it sees it. Dropping it here turned the whole command
                        // into a bare `switch-client` that silently did nothing
                        // (issue #640).
                        "-T" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -T {}", crate::util::quote_arg_if_needed(t)));
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                // The command goes to the server the CLIENT is on, as tmux
                // finds the client before anything else (cmd_find_client).
                // Routing so far picked a session, and from outside a pane
                // that is the most recent one, which need not have any client:
                // a session made after the client attached took the command
                // and it did nothing (follow up to #1028).
                let client_arg = cmd_args
                    .iter()
                    .position(|a| a.as_str() == "-c")
                    .and_then(|i| cmd_args.get(i + 1))
                    .map(|s| s.to_string());
                if let Some(sess) = switch_client_route(l_socket_name.as_deref(), client_arg.as_deref()) {
                    env::set_var("PSMUX_TARGET_SESSION", &sess);
                }
                // #483: the server validates a -t target and replies "ERROR
                // <reason>" for an unresolvable window/pane/session so scripts
                // see a non-zero exit instead of a silent success. A missing/
                // unreachable server keeps the old fire-and-forget behavior.
                match send_control_with_response(cmd) {
                    Ok(resp) => {
                        if let Some(reason) = resp.trim().strip_prefix("ERROR ") {
                            eprintln!("{}", reason);
                            std::process::exit(1);
                        }
                    }
                    Err(_) => {}
                }
                return Ok(());
            }
            // copy-mode - Enter copy mode
            "copy-mode" => {
                let mut cmd = "copy-mode".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-t" | "-s" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" {} {}", cmd_args[i], t));
                                i += 1;
                            }
                        }
                        // Every other flag goes through as written, clusters
                        // included: `copy-mode -Hu` used to match none of the
                        // single-flag arms and reached the server as a bare
                        // `copy-mode`. The server reads the flags with
                        // CopyModeFlags::parse, which handles clusters.
                        s if s.starts_with('-') && s.len() > 1 && s != "--" => {
                            cmd.push_str(&format!(" {}", s));
                        }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                send_control(cmd)?;
                return Ok(());
            }
            // clock-mode - Display a clock
            "clock-mode" => {
                send_control("clock-mode\n".to_string())?;
                return Ok(());
            }
            // choose-buffer - List paste buffers interactively
            "choose-buffer" | "chooseb" => {
                let resp = send_control_with_response("choose-buffer\n".to_string())?;
                print!("{}", resp);
                return Ok(());
            }
            // set-environment / setenv, show-environment / showenv (#775).
            // Every argument is forwarded (quoted when it needs it) and the
            // server's parser applies tmux's flags; a refusal such as
            // `unknown variable: NAME` or `no value specified` is printed on
            // stderr at exit 1, like tmux's cmdq_error.
            "set-environment" | "setenv" | "show-environment" | "showenv" => {
                let verb = if matches!(cmd_args[0].as_str(), "set-environment" | "setenv") {
                    "set-environment"
                } else {
                    "show-environment"
                };
                let mut cmd = verb.to_string();
                for a in &cmd_args[1..] {
                    cmd.push(' ');
                    cmd.push_str(&crate::util::quote_arg_if_needed(a));
                }
                cmd.push('\n');
                let resp = send_control_with_response(cmd)?;
                if let Some(err) = resp.trim_start().strip_prefix("ERROR:") {
                    eprintln!("{}", err.trim());
                    std::process::exit(1);
                }
                print!("{}", resp);
                return Ok(());
            }
            // load-buffer - Load a paste buffer from a file
            "load-buffer" | "loadb" => {
                let mut buffer_name: Option<String> = None;
                let mut file_path: Option<String> = None;
                let mut propagate_to_clipboard = false;
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-b" => {
                            if let Some(b) = cmd_args.get(i + 1) {
                                buffer_name = Some(b.to_string());
                                i += 1;
                            }
                        }
                        // tmux 3.2+: forward the loaded buffer to the outer
                        // terminal's system clipboard. Real tmux does this
                        // via OSC 52 to the host terminal; on Windows we
                        // have direct access to the Win32 clipboard, so
                        // just write to it. Failures are non-fatal
                        // (matches tmux's permissive behavior).
                        "-w" => { propagate_to_clipboard = true; }
                        "-" => { file_path = Some("-".to_string()); }
                        s if !s.starts_with('-') => { file_path = Some(s.to_string()); }
                        _ => {}
                    }
                    i += 1;
                }
                if let Some(path) = file_path {
                    let content = if path == "-" {
                        let mut input = String::new();
                        io::stdin().read_to_string(&mut input)?;
                        input
                    } else {
                        std::fs::read_to_string(&path)?
                    };
                    if propagate_to_clipboard {
                        crate::clipboard::copy_to_system_clipboard_for_command(&content);
                    }
                    let mut cmd = "set-buffer".to_string();
                    if let Some(b) = buffer_name {
                        cmd.push_str(&format!(" -b {}", b));
                    }
                    // Byte-exact transport (see `set-buffer -H` in the server).
                    // The content used to travel as bare words with newlines
                    // escaped to a literal `\n`, so the server's tokenizer ate
                    // it: quote grouping was stripped, tabs and runs of spaces
                    // collapsed to one space, a `;` split the line into two
                    // commands, and the `\n` two-char escape was never undone.
                    // `paste-buffer` then faithfully pasted the damaged text —
                    // `printf '%s' 'ARG'` arrived as `printf %s ARG`.
                    cmd.push_str(&format!(" -H {}", crate::util::hex_encode(content.as_bytes())));
                    cmd.push('\n');
                    send_control(cmd)?;
                }
                return Ok(());
            }
            // save-buffer - Save a paste buffer to a file
            "save-buffer" | "saveb" => {
                let mut buffer_name: Option<String> = None;
                let mut file_path: Option<String> = None;
                let mut append = false;
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-a" => { append = true; }
                        "-b" => {
                            if let Some(b) = cmd_args.get(i + 1) {
                                buffer_name = Some(b.to_string());
                                i += 1;
                            }
                        }
                        "-" => { file_path = Some("-".to_string()); }
                        s if !s.starts_with('-') => { file_path = Some(s.to_string()); }
                        _ => {}
                    }
                    i += 1;
                }
                if let Some(path) = file_path {
                    let mut cmd = "show-buffer".to_string();
                    if let Some(ref b) = buffer_name {
                        cmd.push_str(&format!(" -b {}", b));
                    }
                    cmd.push('\n');
                    let content = send_control_with_response(cmd)?;
                    exit_on_missing_buffer(&content, buffer_name.as_deref());
                    let content = buffer_from_show_reply(&content).to_string();
                    if path == "-" {
                        print!("{}", content);
                    } else if append {
                        use std::fs::OpenOptions;
                        let mut file = OpenOptions::new().append(true).create(true).open(&path)?;
                        file.write_all(content.as_bytes())?;
                    } else {
                        std::fs::write(&path, &content)?;
                    }
                }
                return Ok(());
            }
            // clear-history - Clear pane history
            "clear-history" | "clearhist" => {
                let mut cmd = "clear-history".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-H" => { cmd.push_str(" -H"); }
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                send_control(cmd)?;
                return Ok(());
            }
            // pipe-pane - Pipe pane output to a command
            "pipe-pane" | "pipep" => {
                let mut cmd = "pipe-pane".to_string();
                let mut i = 1;
                let mut options = true;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "--" if options => { cmd.push_str(" --"); options = false; }
                        "-IO" | "-OI" if options => { cmd.push_str(" -I -O"); }
                        "-I" if options => { cmd.push_str(" -I"); }
                        "-O" if options => { cmd.push_str(" -O"); }
                        "-o" if options => { cmd.push_str(" -o"); }
                        "-t" if options => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        // The piped shell command is opaque and must reach the
                        // server as a single token: the server re-flattens the
                        // args with join(" ") and hands the result to a shell,
                        // so a quoted argument containing a space would otherwise
                        // arrive as several arguments (issue #563). Quoting through
                        // quote_arg_if_needed makes that join an identity and
                        // escapes backslashes to match parse_command_line.
                        s => {
                            options = false;
                            cmd.push_str(&format!(" {}", crate::util::quote_arg_if_needed(s)));
                        }
                    }
                    i += 1;
                }
                cmd.push('\n');
                // A direct file sink that could not be opened answers
                // "ERROR: ..."; exiting 0 on it recorded nothing and looked
                // identical to success (same shape as #559). Acceptance
                // answers nothing.
                let resp = send_control_with_response(cmd)?;
                if resp.trim_start().starts_with("ERROR") {
                    eprint!("{}", resp);
                    std::process::exit(1);
                }
                return Ok(());
            }
            // find-window - Search for a window
            "find-window" | "findw" => {
                let mut pattern: Option<String> = None;
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-C" | "-N" | "-T" | "-i" | "-r" | "-Z" => {}
                        "-t" => { i += 1; }
                        s if !s.starts_with('-') => { pattern = Some(s.to_string()); }
                        _ => {}
                    }
                    i += 1;
                }
                if let Some(p) = pattern {
                    let resp = send_control_with_response(format!("find-window {}\n", p))?;
                    print!("{}", resp);
                }
                return Ok(());
            }
            // list-commands -F: expanded by the server's format engine.
            "list-commands" | "lscm" => {
                let resp = send_control_with_response(format!("{}\n", crate::util::quoted_wire_line(&cmd_args)))?;
                if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                    eprintln!("psmux: {}", msg.trim_end());
                    std::process::exit(1);
                }
                print!("{}", resp);
                return Ok(());
            }
            // set-hook - Set a hook
            "set-hook" => {
                // Each argument that needs it goes quoted, so the hook's
                // command stays ONE argument: `set-hook -g h 'cmd1 \; cmd2'`
                // stores the whole list, as tmux does (an argv element is only
                // split when it ENDS in `;`, cmd-parse.y:1094-1103). Joined
                // bare, the server's line splitter cut it at the `\;`, stored
                // `cmd1` and ran `cmd2` there and then. A lone `;` or `\;`
                // argument is left as it was.
                let cmd_str = crate::util::quoted_wire_line(&cmd_args);
                // A name that is no hook: "invalid option: NAME" at exit 1,
                // as tmux's set-hook is set-option (cmd-set-option.c:269).
                let resp = send_control_with_response(format!("{}\n", cmd_str))?;
                if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                    eprintln!("psmux: {}", msg.trim_end());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // show-hooks - Show hooks
            "show-hooks" => {
                let cmd_str: String = cmd_args.iter().map(|s| s.as_str()).collect::<Vec<&str>>().join(" ");
                let resp = send_control_with_response(format!("{}\n", cmd_str))?;
                // A name that is no hook: "invalid option: NAME" at exit 1.
                if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                    eprintln!("psmux: {}", msg.trim_end());
                    std::process::exit(1);
                }
                print!("{}", resp);
                return Ok(());
            }
            // next-layout - Cycle to next layout
            "next-layout" => {
                send_control("next-layout\n".to_string())?;
                return Ok(());
            }
            // previous-layout - Cycle to previous layout
            "previous-layout" => {
                send_control("previous-layout\n".to_string())?;
                return Ok(());
            }
            // choose-tree opens a chooser on an attached client. The flags go
            // to the server as given, since `-s` picks the session list over
            // the tree. choose-window and choose-session are default aliases.
            "choose-tree" => {
                let line = std::iter::once(cmd.to_string())
                    .chain(cmd_args[1..].iter().map(|a| crate::util::quote_arg_if_needed(a)))
                    .collect::<Vec<_>>()
                    .join(" ");
                send_control(format!("{}\n", line))?;
                return Ok(());
            }
            // command-prompt - Open interactive command prompt
            "command-prompt" => {
                // The prompt opens on an attached client, which runs it as it
                // runs a prefix binding's (#789 follow up). Every argument goes
                // to the server as given: this arm used to rebuild the line
                // from -I, -p, -1, -N, -T and -t alone, so the template, -k,
                // -F and -b never arrived.
                let rest: Vec<&str> = cmd_args[1..].iter().map(|s| s.as_str()).collect();
                let spec = crate::client::parse_command_prompt_args(
                    &rest.iter().map(|a| crate::util::quote_arg_if_needed(a)).collect::<Vec<_>>().join(" "),
                );
                // `-t` names a CLIENT (cmd-command-prompt.c:84). A tty name
                // routes to the session that client is attached to, as
                // detach-client's does; anything else was routed as a session.
                if let Some(t) = spec.target.as_deref() {
                    if let Some(wanted) = client_target_tty(t) {
                        match session_holding_client(l_socket_name.as_deref(), &wanted) {
                            Some(sess) => env::set_var("PSMUX_TARGET_SESSION", &sess),
                            None => {
                                eprintln!("psmux: can't find client: {}", t);
                                std::process::exit(1);
                            }
                        }
                    }
                }
                let line = format!(
                    "command-prompt {}\n",
                    rest.iter().map(|a| crate::util::quote_arg_if_needed(a)).collect::<Vec<_>>().join(" ")
                );
                // Without -b the command waits until the prompt closes, as
                // tmux's does, however long that takes.
                let resp = if spec.background {
                    send_control_with_response(line)?
                } else {
                    crate::session::send_control_with_response_wait(line)?
                };
                if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                    eprintln!("psmux: {}", msg.trim_end());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // display-menu - Display a menu
            "display-menu" | "menu" => {
                let parts: Vec<String> = cmd_args.iter().map(|s| {
                    crate::util::quote_arg_if_needed(s)
                }).collect();
                send_control(format!("{}\n", parts.join(" ")))?;
                return Ok(());
            }
            // display-popup - Display a popup window
            "display-popup" | "popup" => {
                // A bad -b (or a flag missing its value) fails here at exit 1
                // with tmux's wording instead of being sent and dropped (#792).
                if let Err(e) = crate::popup::parse_display_popup_args(cmd_args.get(1..).unwrap_or(&[])) {
                    eprintln!("psmux: {}", e);
                    std::process::exit(1);
                }
                let parts: Vec<String> = cmd_args.iter().map(|s| {
                    crate::util::quote_arg_if_needed(s)
                }).collect();
                // The reply comes when the popup closes, however long that
                // takes, and carries its command's exit status, as tmux's
                // client waits for the popup and exits with its status.
                let resp = crate::session::send_control_with_response_wait(format!("{}\n", parts.join(" ")))?;
                match crate::popup::command_line_outcome(&resp) {
                    Ok(0) => return Ok(()),
                    Ok(code) => std::process::exit(code),
                    Err(msg) => {
                        eprintln!("psmux: {}", msg);
                        std::process::exit(1);
                    }
                }
            }
            "new-pane" | "newp" => {
                // The floating pane gets this client's PATH (#829).
                let owned: Vec<String> = cmd_args.iter().map(|s| s.to_string()).collect();
                let owned = crate::cli::with_client_path(&owned, std::env::var_os("PATH").as_deref());
                let parts: Vec<String> = owned.iter().map(|s| {
                    crate::util::quote_arg_if_needed(s)
                }).collect();
                let line = format!("{}\n", parts.join(" "));
                // Read the reply either way: -P prints the new pane id, and a
                // flag a floating pane cannot honour is refused with a message
                // that fire and forget would have dropped at exit 0.
                let resp = send_control_with_response(line)?;
                if let Some(msg) = resp.trim_start().strip_prefix("ERROR:") {
                    eprintln!("psmux: {}", msg.trim());
                    std::process::exit(1);
                }
                print!("{}", resp);
                return Ok(());
            }
            // show-messages prints the server information: tmux's default
            // aliases make info and server-info `show-messages -JT`, and psmux
            // has no message log to show.
            "show-messages" | "showmsgs" => {
                // show-messages -t names a client and may name none
                // (CMD_CLIENT_CANFAIL, cmd-show-messages.c): a client found
                // picks the session it is on, anything else routes as usual.
                let client = env::var("PSMUX_TARGET_FULL").ok().and_then(|t| client_target_tty(&t));
                if let Some(tty) = client {
                    env::remove_var("PSMUX_TARGET_FULL");
                    if let Some(sess) = session_holding_client(l_socket_name.as_deref(), &tty) {
                        env::set_var("PSMUX_TARGET_SESSION", &sess);
                    }
                }
                let resp = send_control_with_response("show-messages\n".to_string())?;
                print!("{}", resp);
                return Ok(());
            }
            // dump-state - print the server's live state JSON (debug / testing aid)
            "dump-state" | "dump" => {
                let resp = send_control_with_response("dump-state\n".to_string())?;
                print!("{}", resp);
                return Ok(());
            }
            // mouse-* - forward raw mouse events to the server (debug / testing aid)
            "mouse-down" | "mouse-drag" | "mouse-up" | "mouse-down-right" | "mouse-up-right"
            | "pane-mouse" | "pane-scroll" | "pane-hwheel" | "copy-drag-begin" => {
                let parts: Vec<String> = cmd_args.iter().map(|s| s.to_string()).collect();
                send_control(format!("{}\n", parts.join(" ")))?;
                return Ok(());
            }
            // start-server / warmup - start the namespace's server
            "start-server" | "start" | "warmup" => {
                // #798: shared mode never reaches the per session standby below.
                crate::server::shared::gate_server_start(l_socket_name.as_deref());
                // psmux's form of a running server with no session is the
                // namespace's __warm__ standby, so start-server makes sure one
                // is up. That also pre-warms the next new-session and Windows
                // Defender's scan cache on the binary (~200-400ms first run).
                //
                // Issue #734: tmux runs the commands queued after start-server
                // (`start-server \; set -g exit-empty off`) on the server it
                // just started (client.c sets CLIENT_STARTSERVER when any
                // command in the list carries CMD_STARTSERVER, then sends the
                // whole list). psmux used to return here and drop the queue,
                // so exit-empty never changed and the empty server stayed
                // invisible. The queue now runs, one command per invocation
                // of this binary with the same global flags, against the
                // standby, which is therefore waited for first.
                let warm_base = crate::session::warm_base_for(l_socket_name.as_deref());
                let tail_start = command_index.map(|i| i + 1).unwrap_or(args.len());
                let queue = crate::cli::split_command_queue(&args[tail_start..]);
                // The first group is start-server's own (empty) argument list.
                let queued: Vec<Vec<String>> = queue.into_iter().skip(1).collect();
                ensure_standby_server(l_socket_name.as_deref(), &warm_base, !queued.is_empty())?;
                if queued.is_empty() {
                    return Ok(());
                }
                // #1147: tmux loads the config when its server starts, then
                // runs the list. The standby loads it again when it is
                // claimed, over a reset of key tables and hooks, which wiped
                // what the list set before its `new-session`; have it do that
                // step now, before the list, so the claim leaves the list's
                // work alone.
                prepare_standby_for_list(&warm_base);
                // Commands before a `new-session` in this list are for the
                // standby it will claim, whatever other session the namespace
                // or the calling pane has: they build that session.
                let list_makes_session = queued.iter().any(|c| matches!(c.first().map(|s| s.as_str()), Some("new-session" | "new")));
                let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("psmux"));
                let globals: Vec<String> = command_index
                    .map(|i| args[1..i].to_vec())
                    .unwrap_or_default();
                // Commands before the first new-session address the standby
                // directly. A new-session claims it, and from then on the
                // queue follows ordinary routing to the session it became.
                let mut route_to_standby = true;
                for command in queued {
                    let mut child = std::process::Command::new(&exe);
                    child.args(&globals).args(&command);
                    if route_to_standby {
                        child.env(crate::session::ROUTE_WARM_ENV, &warm_base);
                        if list_makes_session {
                            child.env(crate::session::ROUTE_WARM_PIN_ENV, "1");
                        }
                    } else {
                        child.env_remove(crate::session::ROUTE_WARM_ENV);
                        child.env_remove(crate::session::ROUTE_WARM_PIN_ENV);
                    }
                    let status = child.status()?;
                    if matches!(command[0].as_str(), "new-session" | "new") {
                        route_to_standby = false;
                    }
                    // tmux stops a command list at the first error.
                    if !status.success() {
                        std::process::exit(status.code().unwrap_or(1));
                    }
                }
                return Ok(());
            }
            // confirm-before - Ask for confirmation before running a command
            "confirm-before" | "confirm" => {
                let parts: Vec<String> = cmd_args.iter().map(|s| {
                    crate::util::quote_arg_if_needed(s)
                }).collect();
                // With nobody attached to show the prompt, tmux fails with
                // `no current client` (cmd-find.c:1298) at exit 1.
                let resp = send_control_with_response(format!("{}\n", parts.join(" ")))?;
                if let Some(msg) = resp.trim_start().strip_prefix("ERROR: ") {
                    eprintln!("psmux: {}", msg.trim_end());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // refresh-client - Refresh the client display
            "refresh-client" | "refresh" => {
                let mut cmd = "refresh-client".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-S" => { cmd.push_str(" -S"); }
                        "-l" => { cmd.push_str(" -l"); }
                        // Control-only flags are forwarded so the server can
                        // reject them with tmux's "not a control client" error
                        // instead of the client silently dropping them.
                        "-C" | "-B" | "-A" | "-f" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" {} {}", cmd_args[i], t));
                                i += 1;
                            } else {
                                cmd.push_str(&format!(" {}", cmd_args[i]));
                            }
                        }
                        "-t" => {
                            if let Some(t) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" -t {}", t));
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                cmd.push('\n');
                let resp = send_control_with_response(cmd)?;
                let trimmed = resp.trim();
                if let Some(reason) = trimmed.strip_prefix("ERROR:") {
                    eprintln!("psmux: {}", reason.trim());
                    std::process::exit(1);
                }
                if !trimmed.is_empty() {
                    print!("{}", resp);
                }
                return Ok(());
            }
            // send-prefix - Send the prefix key to the active pane
            "send-prefix" => {
                send_control("send-prefix\n".to_string())?;
                return Ok(());
            }
            // suspend-client - Suspend client (no-op on Windows)
            "suspend-client" | "suspendc" => {
                // No-op on Windows — no SIGTSTP concept
                return Ok(());
            }
            // lock-client / lock-server / lock-session (no-op on Windows)
            "lock-client" | "lockc" | "lock-server" | "lock" | "lock-session" | "locks" => {
                // No-op on Windows — no terminal locking concept. A
                // lock-session -t still names a session, which tmux finds
                // first: one that is not running is "can't find session".
                // The routing above consumed the -t and pointed
                // PSMUX_TARGET_SESSION at the session it names.
                if matches!(cmd, "lock-session" | "locks") && explicit_session_target {
                    let base = env::var("PSMUX_TARGET_SESSION").unwrap_or_default();
                    if !std::path::Path::new(&crate::paths::port_file(&base)).exists() {
                        let name = match l_socket_name.as_deref() {
                            Some(ns) => base.strip_prefix(&format!("{}__", ns)).unwrap_or(&base).to_string(),
                            None => base.clone(),
                        };
                        eprintln!("can't find session: {}", name);
                        std::process::exit(1);
                    }
                }
                return Ok(());
            }
            // resize-window - Resize window
            "resize-window" | "resizew" => {
                let mut cmd = "resize-window".to_string();
                let mut i = 1;
                while i < cmd_args.len() {
                    let arg = cmd_args[i].as_str();
                    match arg {
                        "-x" | "-y" => {
                            if let Some(v) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" {} {}", arg, v));
                                i += 1;
                            }
                        }
                        "-t" => { i += 1; } // target handled globally
                        _ => { cmd.push_str(&format!(" {}", arg)); }
                    }
                    i += 1;
                }
                cmd.push('\n');
                send_control(cmd)?;
                return Ok(());
            }
            // customize-mode - tmux 3.2+ customize mode
            "customize-mode" => {
                send_control("customize-mode\n".to_string())?;
                return Ok(());
            }
            // show-prompt-history (showphist) and clear-prompt-history
            // (clearphist): the server's arms answer them; the CLI had no arm
            // for either, so both refused as unknown commands.
            "show-prompt-history" | "clear-prompt-history" => {
                let line = cmd_args.iter().map(|a| crate::util::quote_arg_if_needed(a)).collect::<Vec<_>>().join(" ");
                let resp = send_control_with_response(format!("{}\n", line))?;
                if resp.trim_start().starts_with("ERROR") {
                    eprintln!("psmux: {}", resp.trim_start().trim_start_matches("ERROR:").trim());
                    std::process::exit(1);
                }
                print!("{}", resp);
                return Ok(());
            }
            // server-access: multi user access control, which psmux does not
            // have (its server answers it with nothing as well).
            "server-access" => {
                return Ok(());
            }
            // choose-client - List clients interactively
            "choose-client" => {
                // Single-client model — returns current client info
                let resp = send_control_with_response("list-clients\n".to_string())?;
                print!("{}", resp);
                return Ok(());
            }
            // respawn-window - Respawn active pane in window
            "respawn-window" | "respawnw" => {
                // Every argument was dropped here, so `-c <dir>` and the
                // documented `[shell-command]` operand never reached the
                // server (#580). Forward them the way respawn-pane does, with
                // the opaque command quoted into one wire token.
                let mut cmd = "respawn-window".to_string();
                // The respawned process gets this client's PATH (#829).
                if let Some(kv) = crate::cli::client_path_env_value(&cmd_args, std::env::var_os("PATH").as_deref()) {
                    cmd.push_str(&format!(" -e {}", crate::util::quote_arg(&kv)));
                }
                let mut i = 1;
                while i < cmd_args.len() {
                    match cmd_args[i].as_str() {
                        "-k" => { cmd.push_str(" -k"); }
                        "-c" | "-t" => {
                            let flag = cmd_args[i].clone();
                            if let Some(v) = cmd_args.get(i + 1) {
                                cmd.push_str(&format!(" {} {}", flag, crate::util::quote_arg_if_needed(v)));
                                i += 1;
                            }
                        }
                        s => { cmd.push_str(&format!(" {}", crate::util::quote_arg_if_needed(s))); }
                    }
                    i += 1;
                }
                cmd.push('\n');
                // Same contract as respawn-pane: "ERROR: respawn window
                // failed: <cause>" -> stderr + exit 1 (tmux parity).
                let resp = send_control_with_response(cmd)?;
                if resp.trim_start().starts_with("ERROR") {
                    eprintln!("psmux: {}", resp.trim_start().trim_start_matches("ERROR:").trim());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // link-window - Link a window
            "link-window" | "linkw" => {
                let full = cmd_args.iter().map(|s| s.as_str()).collect::<Vec<&str>>().join(" ");
                // #693 item 1: an unresolvable -s, or a destination index
                // already in use, is tmux's message at exit 1, not a silent
                // rc=0 no-op.
                let resp = send_control_with_response(format!("{}\n", full))?;
                if resp.trim_start().starts_with("ERROR") {
                    eprintln!("psmux: {}", resp.trim_start().trim_start_matches("ERROR:").trim());
                    std::process::exit(1);
                }
                return Ok(());
            }
            // unlink-window - Unlink a window
            "unlink-window" | "unlinkw" => {
                // #693 item 2: the -t names the window to unlink and has to
                // travel; it used to be dropped and the ACTIVE window went.
                let full = cmd_args.iter().map(|s| s.as_str()).collect::<Vec<&str>>().join(" ");
                let resp = send_control_with_response(format!("{}\n", full))?;
                if resp.trim_start().starts_with("ERROR") {
                    eprintln!("psmux: {}", resp.trim_start().trim_start_matches("ERROR:").trim());
                    std::process::exit(1);
                }
                return Ok(());
            }
            _ => {
                // A `command-alias` of the server's, or an unknown command.
                // tmux expands a command-alias before cmd_find (cmd-parse.y
                // cmd_parse_expand_alias), so the user's alias wins over a
                // tmux alias or prefix the word also is (`sp`, `li`).
                // `server` is psmux's own server process, never server-access.
                let full_name = Some(cmd)
                    .filter(|c| *c != "server")
                    .and_then(crate::cli::canonical_command_word);
                if let Some(index) = command_index.filter(|_| !cmd.is_empty() && !alias_expanded) {
                    if let Some(result) = run_cli_alias(&args, index, full_name.is_some()) {
                        return result;
                    }
                }
                // A tmux alias no arm takes (`nextl`) or a unique prefix of a
                // tmux name (`list-w`): run again under the full name, so
                // every arm, flag template and route sees one spelling.
                if let Some(full) = full_name {
                    let mut argv = original_argv;
                    if let Some(index) = process_command_index(&argv) {
                        argv[index] = full.to_string();
                        return run_main_with(argv, alias_expanded);
                    }
                }
                // Unknown command - print error and exit
                if !cmd.is_empty() {
                    // tmux's text: "unknown command: x", or "ambiguous
                    // command: x, could be: a, b" for a prefix of several.
                    let error = crate::cli::command_lookup_error(cmd);
                    eprintln!("psmux: {}", error);
                    eprintln!("Run 'psmux --help' for usage information.");
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, error));
                }
            }
        }
    
    // Prevent nesting: similar to tmux checking $TMUX.
    // PSMUX_ACTIVE is set on the client process itself.
    // PSMUX_SESSION is set on child panes spawned by the server.
    // Both indicate we are already inside a psmux PANE; a display-popup child
    // is not one, and tmux attaches happily from there (#537).
    // Override with PSMUX_ALLOW_NESTING=1 if nesting is intentional.
    //
    // This has to happen HERE, before the block below allocates a session name
    // and spawns (or claims) a server. It used to sit further down, after the
    // spawn and after the non-tty version fallback, which made it a refusal in
    // name only: a nested `psmux` printed "nested with care", declined to
    // attach, and left a fully spawned orphan session behind it. It was also
    // unreachable for a non-tty caller, who got the version banner instead of
    // the refusal. Nesting is a property of the environment, not of the
    // terminal, and the cheapest correct moment to refuse is before we build
    // anything.
    //
    // Control mode keeps its long-standing exemption: it returned earlier than
    // the old guard, so it was never subject to this, and an editor driving
    // `-CC` from inside a pane is a legitimate arrangement.
    if control_mode == 0
        && env::var("PSMUX_ALLOW_NESTING").ok().as_deref() != Some("1")
        && crate::util::inside_psmux_pane()
    {
        eprintln!("psmux: sessions should be nested with care, unset PSMUX_SESSION to force");
        return Ok(());
    }

    // Default behavior (bare `psmux` with no command):
    // tmux-compatible: always create a new session with the next available
    // numeric name (0, 1, 2, ...) and attach to it.
    //
    // For both control mode (-C/-CC) and TUI mode, ensure a session server
    // is running before we try to connect.  Real tmux's bare `tmux -CC`
    // starts the server and creates a session automatically; we do the same.

    if env::var("PSMUX_REMOTE_ATTACH").ok().as_deref() != Some("1") {
        let psmux_dir = crate::paths::psmux_dir();
        let session_name = env::var("PSMUX_SESSION_NAME").unwrap_or_else(|_| {
            crate::session::next_session_name(l_socket_name.as_deref())
        });
        // PSMUX_SESSION_NAME names the registry files of the server spawned
        // below, so a name no file name can carry is refused before it is.
        if crate::session::unstorable_name_char(&session_name).is_some() {
            eprintln!("invalid session name: {}", crate::util::visual_escape_message(&session_name));
            std::process::exit(1);
        }
        let port_file_base = if let Some(ref l) = l_socket_name {
            format!("{}__{}", l, session_name)
        } else {
            session_name.clone()
        };
        let port_path = crate::paths::port_file(&port_file_base);
        // When this start began, for the config warnings below: the log the
        // server writes carries its own timestamp and anything older than
        // this start belongs to a previous one (#706).
        let bare_start_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        // If a server is ALREADY alive under this exact name (e.g. PSMUX_SESSION_NAME
        // was set to target an existing session rather than to request a fresh one —
        // this is how -C/-CC control-mode clients attach), do NOT warm-claim or
        // cold-spawn a replacement. Doing so unconditionally (as this block used to)
        // clobbered the live session's port/key/sid files with those of a brand-new,
        // empty-scrollback server on every single bare/control-mode connection,
        // silently orphaning the running session. Mirrors the liveness check the
        // explicit `new-session` command path already performs above.
        let server_already_alive = std::fs::read_to_string(&port_path)
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
            .map(|p| std::net::TcpStream::connect_timeout(
                &format!("127.0.0.1:{}", p).parse().unwrap(),
                Duration::from_millis(100),
            ).is_ok())
            .unwrap_or(false);

        // #798: about to claim or spawn a server; shared mode never does that here.
        if !server_already_alive {
            crate::server::shared::gate_server_start(l_socket_name.as_deref());
        }

        // Try warm server claim first (fast path)
        // Skipped when PSMUX_NO_WARM=1 is set or config has 'set -g warm off',
        // or when the target session is already alive (see above).
        let warm_disabled = server_already_alive
            || std::env::var("PSMUX_NO_WARM").map(|v| v == "1" || v == "true").unwrap_or(false)
            || crate::config::is_warm_disabled_by_config();
        let warm_base = if let Some(ref l) = l_socket_name {
            format!("{}____warm__", l)
        } else {
            "__warm__".to_string()
        };
        let warm_port_path = crate::paths::port_file(&warm_base);
        let mut warm_claimed = false;
        let mut claim_left: Option<String> = None;
        // Atomically CLAIM the warm server before connecting (see the detached
        // path above for the full rationale): renaming the shared __warm__.port
        // file is atomic, so exactly one concurrent new-session wins a given warm
        // server and the rest cold-spawn. Prevents the rapid-creation race where
        // two clients claim the same warm and one session is lost.
        let warm_port_opt = if warm_disabled { None } else {
            std::fs::read_to_string(&warm_port_path).ok().and_then(|s| s.trim().parse::<u16>().ok())
        };
        let warm_claim_path = format!("{}\\{}.claiming.{}", psmux_dir, warm_base, std::process::id());
        if let Some(port) = warm_port_opt {
            if std::fs::rename(&warm_port_path, &warm_claim_path).is_ok() {
            let warm_key = crate::session::read_session_key(&warm_base).unwrap_or_default();
            // A standby left by another build (#1211): end it and start cold.
            if !crate::session::standby_build_matches(&warm_base) {
                crate::session::retire_standby(&format!("127.0.0.1:{}", port), &warm_key);
            } else {
                {
                    let addr = format!("127.0.0.1:{}", port);
                    if let Ok(mut stream) = std::net::TcpStream::connect_timeout(
                        &addr.parse().unwrap(),
                        Duration::from_millis(500),
                    ) {
                        let _ = stream.set_nodelay(true);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(3000)));
                        let _ = write!(stream, "AUTH {}\n", warm_key);
                        let client_cwd = std::env::current_dir()
                            .ok()
                            .and_then(|p| p.to_str().map(|s| s.to_string()));
                        // See the new-session claim above: -p is what lets a bare
                        // `psmux` in a shell with PSMUX_PRIORITY set reach a standby
                        // that was spawned long before that shell (#608).
                        let claim_prio = crate::platform::claim_priority_arg();
                        // -e hands the standby THIS shell's whole environment,
                        // which is what a cold spawn would have given it (#659).
                        let env_flag = match crate::client_env::write_own_environment(
                            &crate::client_env::claim_env_file(&warm_base),
                        ) {
                            Some(ref p) => format!(" -e {}", crate::util::quote_arg(p)),
                            None => String::new(),
                        };
                        if let Some(ref cwd) = client_cwd {
                            let _ = write!(stream, "claim-session {} {} -p {}{}\n", crate::util::quote_arg(&session_name), crate::util::quote_arg(cwd), crate::util::quote_arg(&claim_prio), env_flag);
                        } else {
                            let _ = write!(stream, "claim-session {} -p {}{}\n", crate::util::quote_arg(&session_name), crate::util::quote_arg(&claim_prio), env_flag);
                        }
                        let _ = stream.flush();
                        // Committed: we atomically own this warm (won the .port
                        // rename) and have sent claim-session, so it WILL become our
                        // session. Set warm_claimed NOW so a slow/missing response
                        // does not trigger a duplicate cold spawn (the duplicate was
                        // the residual cause of rapid-creation session loss). The OK
                        // read below still waits for the rename to finish (issue
                        // #136), and the port-file wait after this block covers a
                        // slow response.
                        warm_claimed = true;
                        // Use send_auth_cmd_response pattern: read AUTH
                        // "OK" line first, then read the claim-session
                        // response.  Previously a single raw read() would
                        // pick up only the AUTH "OK" and proceed before
                        // the server finished renaming port/key files,
                        // causing "auth failed" on the subsequent attach
                        // (issue #136).
                        if let Ok(reader_stream) = stream.try_clone() {
                            let mut br = std::io::BufReader::new(reader_stream);
                            let mut auth_line = String::new();
                            if std::io::BufRead::read_line(&mut br, &mut auth_line).unwrap_or(0) > 0
                                && auth_line.trim().starts_with("OK")
                            {
                                // Auth succeeded — now wait for the claim
                                // response so files are renamed before we
                                // try to attach.
                                let mut claim_line = String::new();
                                let got = std::io::BufRead::read_line(&mut br, &mut claim_line).unwrap_or(0) > 0;
                                if got && claim_line.contains("OK") {
                                    warm_claimed = true;
                                } else if got && claim_line.contains("ERR") {
                                    // Explicit rejection: this server is NOT a warm
                                    // server (stale __warm__.port -> already-claimed
                                    // session, or OS port reuse). Do NOT commit; the
                                    // handoff file was already consumed above, so the
                                    // bad warm pointer self-heals. Cold-spawn instead
                                    // of waiting ~5s for a session that never appears.
                                    warm_claimed = false;
                                }
                                // No/garbled response: leave warm_claimed = true
                                // (set above) to preserve the rapid-creation race
                                // fix — we own a live warm that will complete.
                            }
                        }
                    }
                }
            }
            }
            // Orphaned handoff file: server wrote <session>.port on success. A
            // committed claim keeps it until the wait for that file below ends,
            // as until then it may be the standby's only registry entry (#1217).
            if warm_claimed {
                claim_left = Some(warm_claim_path.clone());
            } else {
                let _ = std::fs::remove_file(&warm_claim_path);
            }
            // Same for the environment handoff (#659): the server deletes it as
            // it reads it, so this only catches a claim that never got there.
            let _ = std::fs::remove_file(crate::client_env::claim_env_file(&warm_base));
        }


        if !warm_claimed && !server_already_alive {
            // Cold path: spawn a new background server
            let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("psmux"));
            let mut server_args: Vec<String> = vec!["server".into(), "-s".into(), session_name.clone()];
            // Propagate the -L socket namespace so the cold-spawned server writes
            // its port/key files under the namespaced base (<ns>__<session>) that
            // the client waits on below. Without this, bare `psmux -L <ns>` (no
            // warm server to claim → always cold path) spawned a DEFAULT-namespace
            // server, the namespaced port file never appeared, and the attach
            // timed out then failed with "handle is invalid" / exit 1.
            if let Some(ref l) = l_socket_name {
                server_args.push("-L".into());
                server_args.push(crate::session::namespace_label(l));
            }
            #[cfg(windows)]
            crate::platform::spawn_server_hidden(&exe, &server_args)?;
            #[cfg(not(windows))]
            {
                let mut cmd = std::process::Command::new(&exe);
                for a in &server_args { cmd.arg(a); }
                cmd.stdin(std::process::Stdio::null());
                cmd.stdout(std::process::Stdio::null());
                cmd.stderr(std::process::Stdio::null());
                let _child = cmd.spawn().map_err(|e| io::Error::new(io::ErrorKind::Other, format!("failed to spawn server: {e}")))?;
            }
        }

        // Wait for the session's port file before attaching. This covers BOTH the
        // cold spawn (server writes it on startup) AND a committed warm claim whose
        // rename of __warm__.port -> <session>.port may still be completing — so the
        // attach never races ahead of the rename (issue #136).
        for _ in 0..500 {
            if std::path::Path::new(&port_path).exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Some(claim) = claim_left.take() {
            let _ = std::fs::remove_file(claim);
        }

        // A bare `psmux` reaches the same TUI as `new-session` but through this
        // block, which had no config warning reporting at all, so the commonest
        // way to start psmux never showed them (#706). Nothing to say when the
        // server was already up: it read no config for this client.
        if !server_already_alive {
            // The round trip inside needs to know which server to ask, and a
            // bare start has no `-t` to have set it, so it would resolve to
            // `default` and fail. Point it at the session about to be attached
            // and put the variable back: what an explicit `-t` means is load
            // bearing further down (#485), so this must not outlive the call.
            let saved_target = env::var("PSMUX_TARGET_SESSION").ok();
            env::set_var("PSMUX_TARGET_SESSION", &port_file_base);
            surface_config_warnings(bare_start_epoch, false);
            match saved_target {
                Some(v) => env::set_var("PSMUX_TARGET_SESSION", v),
                None => env::remove_var("PSMUX_TARGET_SESSION"),
            }
        }

        // Now attach to the session
        env::set_var("PSMUX_SESSION_NAME", &port_file_base);
        env::set_var("PSMUX_REMOTE_ATTACH", "1");
    }

    // Control mode: connect to server with CONTROL/CONTROL_NOECHO protocol
    // instead of launching the TUI client. Must be checked before the
    // is_terminal() gate since control mode reads from piped stdin.
    if control_mode > 0 {
        return run_control_mode(control_mode);
    }
    // Scrollback client: the host terminal gets the active pane's own output
    // bytes instead of frames, so its scrollback works (crate::scrollback).
    if let Some(flags) = scrollback {
        return crate::scrollback::run(flags);
    }

    // Raw VT pipe detection: under mintty (Git Bash/MSYS2, issue #474) and
    // under `ssh -T` (the Win10 SSH mouse workaround), stdin/stdout are pipes,
    // not a console. Read and write VT bytes directly instead of using console
    // APIs or routing them through ConPTY.
    let pipe_vt = crate::ssh_input::stdin_is_vt_pipe();

    // The nesting guard used to live here. It now runs before the session
    // spawn further up, so a refused nested invocation leaves nothing behind.

    // If stdin is not a terminal (headless/non-interactive environment, e.g.
    // winget validation pipeline), print version and exit cleanly — starting
    // a TUI session would fail without an interactive console. A Cygwin pty
    // IS a terminal (a human sits on the mintty side) even though it is
    // technically a pipe. The same is true of an interactive `ssh -T` channel.
    //
    // Only a BARE invocation reaches this. Anything that already knows what it
    // was asked to do must answer for itself before here, or the version
    // becomes a success report for work that never happened.
    if !std::io::stdin().is_terminal() && !pipe_vt {
        print_version();
        return Ok(());
    }
    env::set_var("PSMUX_ACTIVE", "1");

    // Same reasoning as the server (#608), for the other half of the keystroke
    // path: this process reads the console input buffer and writes the frames,
    // and the console window belongs to the terminal host, not to us, so we
    // never inherit its foreground boost. Placed after the non-terminal bail so
    // a scripted `psmux` that only prints its version does not touch its class.
    // Fail open: a refused SetPriorityClass is ignored.
    let client_priority = crate::platform::resolve_priority(
        crate::config::priority_from_config().as_deref(),
        true,
    );
    crate::platform::set_process_priority(&client_priority);

    let mut stdout = crate::platform::create_writer();
    enable_virtual_terminal_processing();
    if pipe_vt {
        // The local wrapper (or Cygwin pty) is already raw on the terminal
        // side; enable_raw_mode would call SetConsoleMode on this pipe handle
        // and fail with ERROR_INVALID_FUNCTION.
        // crossterm's ANSI detection needs TERM set to take the pure-ANSI
        // path on Windows — mintty always sets it, but make sure.
        if env::var("TERM").is_err() {
            env::set_var("TERM", "xterm-256color");
        }
        let _ = enable_raw_mode();
    } else {
        enable_raw_mode()?;
    }

    // Issue #473: ask the host terminal for its colors (OSC 10/11/4, ?996n)
    // BEFORE the input pump starts, so the replies cannot be misread as
    // keystrokes.  The client reports the result to the server on attach,
    // letting the server answer the same queries from pane applications.
    // Skipped in pipe mode: the query/reply machinery is console-based.
    if !pipe_vt {
        let _ = crate::types::HOST_COLORS_SPEC.set(crate::platform::query_host_terminal_colors());
    }

    // Detect terminal type for input handling.
    // Use VT input parsing for SSH sessions and terminals that send VT mouse
    // sequences through ConPTY (e.g. JetBrains JediTerm).
    let use_vt_input = crate::ssh_input::needs_vt_input();

    // For standard terminals (not SSH), clear VTI flag from stdin if
    // crossterm or another layer set it. Keeps normal ReadConsoleInputW
    // behavior via proper INPUT_RECORDs.
    if !use_vt_input && !pipe_vt {
        crate::platform::disable_vti_on_stdin();
    }

    // The alternate screen is entered by the first frame instead of here
    // (issue #700): whether to enter it at all depends on the server's
    // `terminal-overrides` (`*:smcup@:rmcup@` keeps the host terminal on its
    // main screen), and that value arrives with the first frame.
    crate::terminal_overrides::arm_client_screen();
    // No `EnableBlinking` here. It is DEC private mode 12, `\x1b[?12h`, and it
    // turned the cursor's blinking on for every attach, whatever the terminal
    // was set to, which is the opposite of leaving the cursor alone. tmux
    // sends no such thing: `tty_start_tty` (tty.c) sends `cnorm`, which is
    // visibility, and the blink rides along with the shape in DECSCUSR when a
    // shape is asked for at all.
    execute!(stdout, EnableMouseCapture)?;
    if crate::ssh_input::host_bracketed_paste(
        use_vt_input || pipe_vt,
        crate::ssh_input::is_conemu_host(),
    ) {
        execute!(stdout, EnableBracketedPaste)?;
    }
    apply_cursor_style(&mut stdout)?;

    let input = if pipe_vt {
        InputSource::new_pipe()?
    } else {
        InputSource::new(use_vt_input)?
    };

    if pipe_vt {
        // Learn the real terminal size over the pipe (XTWINOPS) before the
        // first draw; the reader thread records the reply for the backend.
        // Also enable SGR mouse / focus / bracketed paste directly. With
        // `ssh -T`, these bytes reach the client terminal without ConPTY.
        crate::ssh_input::pipe_send_modes_enable();
        crate::ssh_input::request_pipe_terminal_size();
        for _ in 0..50 {
            if crate::platform::pipe_term_size().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if crate::platform::pipe_term_size().is_none() {
            // No reply (terminal doesn't speak XTWINOPS) — a sane default
            // beats failing; a later reply corrects it live.
            crate::platform::set_pipe_term_size(120, 30);
        }
    }

    let backend = crate::platform::PsmuxBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // For console-backed VT input (SSH / JetBrains), explicitly (re-)send
    // mouse-enable escape sequences. ConPTY may have consumed crossterm's
    // EnableMouseCapture output without forwarding it. Pipe mode already sent
    // its safe mode set above and must not enter this ConPTY-specific path.
    if use_vt_input && !pipe_vt {
        send_mouse_enable();
    } else if !pipe_vt {
        // Local console: write the DECSET registration explicitly instead of
        // relying solely on ConPTY synthesizing it from ENABLE_MOUSE_INPUT.
        // Windows Terminal tracks this registration and can silently drop it
        // later; the client re-arms it periodically with the same call.
        crate::ssh_input::send_mouse_keepalive();
    }

    // Loop to handle session switching without spawning new processes
    let result = loop {
        let result = run_remote(&mut terminal, &input);
        if crate::debug_log::reconnect_log_enabled() {
            crate::debug_log::reconnect_log(&format!(
                "run_remote returned {} (switch pending={})",
                match &result { Ok(()) => "Ok".to_string(), Err(e) => format!("Err: {}", e) },
                env::var("PSMUX_SWITCH_TO").is_ok()
            ));
        }
        
        // Check if we should switch to another session
        if let Ok(switch_to) = env::var("PSMUX_SWITCH_TO") {
            env::remove_var("PSMUX_SWITCH_TO");
            // Remember the session THIS client is leaving, before the variable
            // that names it is overwritten. This process spans both sides of a
            // switch (one server per session, so the client re-attaches
            // elsewhere), which makes it the only place that knows the pair.
            // It is handed to the next server on the attach handshake so
            // `switch-client -l` can answer from this client's own history
            // instead of a machine-wide file that any other client may have
            // written (issue #566).
            if let Ok(leaving) = env::var("PSMUX_SESSION_NAME") {
                if !leaving.is_empty() && leaving != switch_to {
                    env::set_var("PSMUX_CLIENT_LAST_SESSION", &leaving);
                }
            }
            env::set_var("PSMUX_SESSION_NAME", &switch_to);
            // Update last_session file. This stays the routing hint it always
            // was (resolve_last_session_name_ns consumes it); it is no longer
            // what -l reads.
            let last_path = crate::paths::psmux_dir_file("last_session");
            let _ = std::fs::write(&last_path, &switch_to);
            // A switch is an attach: tmux restamps the session a client moves to
            // (`server_client_set_session` -> `session_update_activity`). Bare CLI
            // routing ranks by that stamp (issue #603).
            crate::session::touch_session_activity(&switch_to);
            // Continue loop to attach to new session
            continue;
        }
        
        break result;
    };

    // Terminal cleanup — always runs, even on error, to prevent leaked
    // SGR attributes (invisible text), stuck raw mode, or stale cursor style.
    let _ = disable_raw_mode();
    let out = terminal.backend_mut();
    // Reset all SGR attributes (fg/bg color, bold, hidden, etc.) BEFORE
    // leaving the alternate screen.  SGR state is global and NOT restored
    // by the alternate-screen save/restore mechanism (\x1b[?1049l).
    // Without this, the last ratatui frame's foreground color can persist
    // into the main screen, making typed text invisible.
    let _ = execute!(out, crossterm::style::Print("\x1b[0m"));
    // Put the cursor back the way this client found it, and only when it
    // moved it at all. A session that never asked for a shape or a blink
    // leaves the terminal the cursor its user configured, on the way out as on
    // the way in, which is why `DisableBlinking` is gone with its counterpart
    // at attach.
    //
    // The shape first, then the blink, because on Windows Terminal a DECSCUSR
    // code carries the blink with it: measured, `ESC [ 6 q` turned the
    // reported mode 12 from set to reset and `ESC [ 0 q` turned it back.
    //
    // tmux stops at the equivalent of `ESC [ 0 q` here (`tty_stop_tty`,
    // tty.c, sends `Se` or `Ss 0`), which is the TERMINAL's default and not
    // where the user was. psmux asks at attach what the terminal was drawing,
    // so it can put that back instead, and falls back to tmux's reset for a
    // terminal that will not say.
    if let Some(code) = crate::rendering::shape_restore() {
        let _ = execute!(out, crossterm::style::Print(format!("\x1b[{} q", code)));
    }
    if let Some(on) = crate::rendering::blink_restore() {
        let _ = execute!(out, crossterm::style::Print(if on { "\x1b[?12h" } else { "\x1b[?12l" }));
    }
    // The cursor colour back to the terminal's own, when this client set one.
    if crate::rendering::cursor_colour_restore() {
        let _ = execute!(out, crossterm::style::Print(crate::rendering::CURSOR_COLOUR_RESET));
    }
    let _ = execute!(out, DisableMouseCapture, DisableBracketedPaste);
    // Leaves the alternate screen, or with `rmcup@` clears the main one (#700).
    crate::terminal_overrides::client_screen_stop(out);
    let _ = terminal.show_cursor();
    result
}

/// Whether the control client diagnostics log is on (PSMUX_CC_DEBUG set to
/// anything but empty or "0").
fn cc_debug_enabled() -> bool {
    matches!(env::var_os("PSMUX_CC_DEBUG"), Some(v) if !v.is_empty() && v != "0")
}

/// Write one diagnostics log line with a single write, so the stdin and
/// relay threads, which hold separate handles, never split each other's lines.
fn cc_log_write(f: &mut std::fs::File, args: std::fmt::Arguments) {
    let mut line = args.to_string();
    line.push('\n');
    let _ = f.write_all(line.as_bytes());
}

/// The kind of a server line for the diagnostics log: the notification or
/// guard word (`%begin`, `%output`, ...) for a `%` line, else `data`. Only
/// the leading word is kept, so no line contents reach the log.
fn cc_debug_line_kind(line: &[u8]) -> &str {
    if line.first() != Some(&b'%') {
        return "data";
    }
    let end = line.iter().position(|b| !(b.is_ascii_alphanumeric() || *b == b'-' || *b == b'%'))
        .unwrap_or(line.len());
    match std::str::from_utf8(&line[..end.min(32)]) {
        Ok(w) if w.len() > 1 => w,
        _ => "data",
    }
}

/// Run as a control mode client (psmux -C or psmux -CC).
/// Connects to the server via TCP, sends CONTROL/CONTROL_NOECHO,
/// reads commands from stdin and prints responses/notifications to stdout.
///
/// When running over SSH with a ConPTY console, Windows ConPTY silently
/// consumes DCS escape sequences (including the `\x1bP1000p` that iTerm2
/// uses to detect tmux control mode) and also interleaves its own cursor
/// positioning sequences into the output, corrupting the line-based
/// protocol.  To bypass ConPTY, the SSH client must disable PTY allocation
/// so that stdin/stdout are raw pipes: `ssh -T user@host tmux -CC`.
fn run_control_mode(mode: u8) -> io::Result<()> {
    // The diagnostics log is opt in (PSMUX_CC_DEBUG=1). It records event
    // kinds, byte counts, timings and errors only: never what was read from
    // stdin, never what the server sent, never environment values.
    let psmux_dir = crate::paths::psmux_dir();
    let _ = std::fs::create_dir_all(&psmux_dir);
    let cc_log_file_path = crate::paths::psmux_dir_file("cc_debug.log");
    let cc_log_path: Option<String> = if cc_debug_enabled() {
        Some(cc_log_file_path)
    } else {
        // Older builds always wrote this file with full stream contents;
        // remove one left behind (best effort).
        let _ = std::fs::remove_file(&cc_log_file_path);
        None
    };
    let mut log_file = cc_log_path.as_ref().and_then(|p| std::fs::File::create(p).ok());
    macro_rules! cclog {
        ($($arg:tt)*) => {
            if let Some(ref mut f) = log_file {
                cc_log_write(f, format_args!($($arg)*));
                let _ = f.flush();
            }
        }
    }
    cclog!("=== psmux control mode log ===");
    cclog!("time: {:?}", std::time::SystemTime::now());
    cclog!("mode: {}", if mode == 1 { "CONTROL" } else { "CONTROL_NOECHO" });
    for var in ["USERPROFILE", "HOME", "SSH_CLIENT", "SSH_CONNECTION", "PSMUX_SESSION_NAME", "PSMUX_REMOTE_ATTACH"] {
        cclog!("{} set: {}", var, env::var_os(var).is_some());
    }

    // Win32 handle diagnostics
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetStdHandle(nStdHandle: u32) -> *mut std::ffi::c_void;
            fn GetFileType(hFile: *mut std::ffi::c_void) -> u32;
            fn PeekNamedPipe(
                hNamedPipe: *mut std::ffi::c_void,
                lpBuffer: *mut u8,
                nBufferSize: u32,
                lpBytesRead: *mut u32,
                lpTotalBytesAvail: *mut u32,
                lpBytesLeftThisMessage: *mut u32,
            ) -> i32;
            fn GetLastError() -> u32;
        }
        const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
        const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
        unsafe {
            let h_in = GetStdHandle(STD_INPUT_HANDLE);
            let h_out = GetStdHandle(STD_OUTPUT_HANDLE);
            let ft_in = GetFileType(h_in);
            let ft_out = GetFileType(h_out);
            // FILE_TYPE_UNKNOWN=0, FILE_TYPE_DISK=1, FILE_TYPE_CHAR=2, FILE_TYPE_PIPE=3
            cclog!("stdin_handle: 0x{:x} (file_type={})", h_in as u64, ft_in);
            cclog!("stdout_handle: 0x{:x} (file_type={})", h_out as u64, ft_out);
            // Try to peek stdin to see if pipe is alive
            let mut avail: u32 = 0;
            let peek_ok = PeekNamedPipe(h_in, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut());
            let last_err = GetLastError();
            cclog!("stdin PeekNamedPipe: ok={} avail={} last_error={}", peek_ok, avail, last_err);
        }
        cclog!("stdin_is_terminal: {}", std::io::stdin().is_terminal());
        cclog!("stdout_is_terminal: {}", std::io::stdout().is_terminal());
    }

    // Detect ConPTY + SSH: control mode over SSH requires raw pipe I/O.
    // ConPTY injects cursor-positioning escape sequences between protocol
    // lines, corrupting the tmux control protocol for iTerm2.
    //
    // Detection: if stdout IS a console handle directly, we know ConPTY is
    // active. However, when DefaultShell is pwsh, stdout is a pipe from pwsh
    // and we cannot reliably distinguish ConPTY-backed pipes from raw pipes.
    // We only block the definite case (direct console handle).
    // ConPTY raw passthrough: when stdin/stdout are consoles (e.g. ssh -t
    // allocated a PTY), put them into raw mode so ConPTY doesn't cook bytes
    // (line buffering, ECHO, NL<->CRLF) or interpret VT sequences. This
    // lets the tmux DCS protocol flow intact regardless of `ssh -T` vs
    // `ssh -t`. Some clients (e.g. iTerm2's tmux integration) close stdin
    // on the SSH session shortly after seeing the DCS opener when no PTY
    // is allocated, so supporting `ssh -t` is required for them.
    // The guard puts the console modes back when control mode ends.
    let console = crate::platform::RawVtConsole::enable();
    if let Some(c) = console.stdin {
        cclog!("ConPTY stdin: mode 0x{:x} -> 0x{:x} (set ok={})", c.before, c.after, c.set_ok as i32);
    }
    if let Some(c) = console.stdout {
        cclog!("ConPTY stdout: mode 0x{:x} -> 0x{:x} (set ok={})", c.before, c.after, c.set_ok as i32);
    }
    // Whether stdin is a console whose own echo is switched off above.
    let stdin_console = console.stdin.is_some();

    let session_name = env::var("PSMUX_SESSION_NAME")
        .unwrap_or_else(|_| "default".to_string());

    // Send CONTROL, CONTROL_QUIET or CONTROL_NOECHO.
    //
    // tmux itself never echoes a command line. What a `tmux -C` user at a
    // terminal sees is the tty's own echo, and a pipe has none (issue #857).
    // The console's echo was switched off above to read it raw, so the
    // server stands in for it (CONTROL); a pipe, or a Cygwin pty that still
    // echoes for itself, gets no echo at all (CONTROL_QUIET).
    let mode_str = match (mode, stdin_console) {
        (1, true) => "CONTROL",
        (1, false) => "CONTROL_QUIET",
        _ => "CONTROL_NOECHO",
    };
    let (reader, mut write_stream) = match crate::session::open_control_connection(&session_name, mode_str) {
        Ok(conn) => conn,
        Err(e) => { cclog!("FATAL: {}", e); return Err(e); }
    };
    cclog!("{} sent, starting I/O threads", mode_str);

    // Spawn a thread to read server responses/notifications and print to stdout
    let reader_stream = reader.get_ref().try_clone()?;
    let cc_log_out = cc_log_path.clone();
    // Set once stdin has ended: from then on the main thread owns the exit
    // (it drains the reader and prints %exit itself).
    let stdin_closed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stdin_closed_rd = stdin_closed.clone();
    // The last %exit line the server relayed, if the stream ended right
    // after one, so the client does not print a second %exit.
    let relayed_exit: std::sync::Arc<std::sync::Mutex<Option<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let relayed_exit_rd = relayed_exit.clone();
    let reader_thread = std::thread::spawn(move || {
        let relay = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut br = io::BufReader::new(reader_stream);
            // Bytes, not String: a server line is relayed exactly as sent,
            // and a stray invalid UTF-8 byte must not end the relay either.
            let mut line: Vec<u8> = Vec::new();
            let stdout = io::stdout();
            let start = std::time::Instant::now();
            let mut log_file = cc_log_out.as_ref().and_then(|p| {
                std::fs::OpenOptions::new().append(true).open(p).ok()
            });
            loop {
                line.clear();
                match br.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if let Some(ref mut f) = log_file {
                            cc_log_write(f, format_args!("[{:>8.3}s] OUT {} ({} bytes)",
                                start.elapsed().as_secs_f64(), cc_debug_line_kind(&line),
                                line.len()));
                        }
                        let is_exit = line.starts_with(b"%exit")
                            && matches!(line.get(5), None | Some(b' ') | Some(b'\n') | Some(b'\r'));
                        if let Ok(mut slot) = relayed_exit_rd.lock() {
                            *slot = if is_exit {
                                Some(String::from_utf8_lossy(&line).trim_end().to_string())
                            } else {
                                None
                            };
                        }
                        let mut out = stdout.lock();
                        let _ = out.write_all(&line);
                        let _ = out.flush();
                    }
                }
            }
        }));
        // The relay is over: the server closed the connection, the read
        // failed, or the relay itself panicked. A control client with no
        // relay is useless, so leave like tmux's client does on losing its
        // server (client.c: print %exit, exit) instead of lingering with
        // stdin still forwarding into the void (#712).
        if stdin_closed_rd.load(std::sync::atomic::Ordering::Acquire) {
            return; // the main thread is already shutting down and prints %exit
        }
        let relayed = relayed_exit_rd.lock().ok().and_then(|s| s.clone());
        let (exit_line, code) = match (&relay, &relayed) {
            // The server said why (detach, kill-server, too far behind).
            // tmux exits 1 when the server shut down under it.
            (Ok(()), Some(l)) => (None, if l == "%exit server exited" { 1 } else { 0 }),
            (Ok(()), None) => (Some("%exit server exited unexpectedly"), 1),
            (Err(_), _) => (Some("%exit"), 1),
        };
        if control_mode_finish(mode, exit_line) {
            std::process::exit(code);
        }
    });

    // Read commands from stdin and send to server.
    // iTerm2's tmux integration sends \r as the command terminator by default
    // (TmuxGateway.newline = @"\r"). On Linux/macOS the PTY's ICRNL flag
    // translates \r → \n, but Windows ConPTY may not always do this.
    // Read raw bytes and translate bare \r to \n to avoid blocking the
    // server's read_line (which splits on \n only).
    let mut stdin_buf = [0u8; 4096];
    let stdin_start = std::time::Instant::now();
    let mut stdin_log_file = cc_log_path.as_ref().and_then(|p| {
        std::fs::OpenOptions::new().append(true).open(p).ok()
    });
    if let Some(ref mut f) = stdin_log_file {
        cc_log_write(f, format_args!("[{:>8.3}s] stdin reader started",
            stdin_start.elapsed().as_secs_f64()));
        let _ = f.flush();
    }

    // Retain raw Win32 ReadFile for non-console input to handle SSH pipe edge cases.
    // Windows sshd may close the stdin pipe before the SSH channel is
    // fully established (race condition). We use PeekNamedPipe to
    // distinguish a genuinely broken pipe from a temporary condition.
    #[cfg(windows)]
    let stdin_handle = {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetStdHandle(nStdHandle: u32) -> *mut std::ffi::c_void;
        }
        unsafe { GetStdHandle((-10i32) as u32) }
    };
    #[cfg(not(windows))]
    let stdin_handle = ();

    let mut total_bytes_read: u64 = 0;
    let mut eof_retries: u32 = 0;
    const MAX_EOF_RETRIES: u32 = 20; // 20 * 50ms = 1 second of retries

    #[cfg(windows)]
    let mut console_reader = crate::platform::ControlConsoleReader::default();
    loop {
        // Console reads preserve raw control characters and split UTF-16 pairs.
        // Non-console handles retain raw reads and the SSH startup retries below.
        #[cfg(windows)]
        // `stdin_console` is GetConsoleMode, not is_terminal(): Rust's
        // is_terminal() is also true for an MSYS2 or Cygwin pty pipe (mintty,
        // Git Bash, Cygwin sshd), and ReadConsoleW fails on a pipe.
        let read_result = if stdin_console {
            console_reader.read(&mut stdin_buf)
        } else {
            #[link(name = "kernel32")]
            extern "system" {
                fn ReadFile(
                    hFile: *mut std::ffi::c_void,
                    lpBuffer: *mut u8,
                    nNumberOfBytesToRead: u32,
                    lpNumberOfBytesRead: *mut u32,
                    lpOverlapped: *mut std::ffi::c_void,
                ) -> i32;
                fn GetLastError() -> u32;
                fn PeekNamedPipe(
                    hNamedPipe: *mut std::ffi::c_void, lpBuffer: *mut u8, nBufferSize: u32,
                    lpBytesRead: *mut u32, lpTotalBytesAvail: *mut u32,
                    lpBytesLeftThisMessage: *mut u32,
                ) -> i32;
            }
            let mut bytes_read: u32 = 0;
            let ok = unsafe {
                ReadFile(
                    stdin_handle,
                    stdin_buf.as_mut_ptr(),
                    stdin_buf.len() as u32,
                    &mut bytes_read,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                // ERROR_BROKEN_PIPE = 109, ERROR_NO_DATA = 232
                if err == 109 || err == 232 {
                    // Pipe is broken. Check if we should retry.
                    if total_bytes_read == 0 && eof_retries < MAX_EOF_RETRIES {
                        eof_retries += 1;
                        if let Some(ref mut f) = stdin_log_file {
                            if eof_retries <= 5 || eof_retries % 20 == 0 {
                                cc_log_write(f, format_args!("[{:>8.3}s] stdin pipe broken (err={}), retry {}/{}",
                                    stdin_start.elapsed().as_secs_f64(), err, eof_retries, MAX_EOF_RETRIES));
                                let _ = f.flush();
                            }
                        }
                        std::thread::sleep(Duration::from_millis(50));
                        // Re-check pipe state
                        let mut avail: u32 = 0;
                        let peek_ok = unsafe {
                            PeekNamedPipe(stdin_handle, std::ptr::null_mut(), 0,
                                std::ptr::null_mut(), &mut avail, std::ptr::null_mut())
                        };
                        if peek_ok != 0 {
                            // Pipe is alive again!
                            if let Some(ref mut f) = stdin_log_file {
                                cc_log_write(f, format_args!("[{:>8.3}s] stdin pipe recovered! avail={}",
                                    stdin_start.elapsed().as_secs_f64(), avail));
                                let _ = f.flush();
                            }
                        }
                        continue;
                    }
                    if let Some(ref mut f) = stdin_log_file {
                        cc_log_write(f, format_args!("[{:>8.3}s] stdin pipe broken (err={}), giving up after {} retries",
                            stdin_start.elapsed().as_secs_f64(), err, eof_retries));
                        cc_log_write(f, format_args!("HINT: check DefaultShell and SSH client settings"));
                        let _ = f.flush();
                    }
                    // Do NOT print to stderr: it travels through the SSH
                    // session and corrupts iTerm2's tmux control protocol.
                    // Diagnostics go to cc_debug.log when PSMUX_CC_DEBUG=1.
                    Err(io::Error::from_raw_os_error(err as i32))
                } else {
                    if let Some(ref mut f) = stdin_log_file {
                        cc_log_write(f, format_args!("[{:>8.3}s] stdin ReadFile error: {}",
                            stdin_start.elapsed().as_secs_f64(), err));
                        let _ = f.flush();
                    }
                    Err(io::Error::from_raw_os_error(err as i32))
                }
            } else if bytes_read == 0 {
                // ReadFile succeeded but 0 bytes = EOF
                if total_bytes_read == 0 && eof_retries < MAX_EOF_RETRIES {
                    eof_retries += 1;
                    if let Some(ref mut f) = stdin_log_file {
                        if eof_retries <= 5 || eof_retries % 20 == 0 {
                            cc_log_write(f, format_args!("[{:>8.3}s] stdin EOF (0 bytes), retry {}/{}",
                                stdin_start.elapsed().as_secs_f64(), eof_retries, MAX_EOF_RETRIES));
                            let _ = f.flush();
                        }
                    }
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                if let Some(ref mut f) = stdin_log_file {
                    cc_log_write(f, format_args!("[{:>8.3}s] stdin EOF, giving up after {} retries",
                        stdin_start.elapsed().as_secs_f64(), eof_retries));
                    let _ = f.flush();
                }
                Ok(0usize)
            } else {
                eof_retries = 0;
                Ok(bytes_read as usize)
            }
        };

        #[cfg(not(windows))]
        let read_result = {
            use std::io::Read;
            let stdin = io::stdin();
            stdin.lock().read(&mut stdin_buf)
        };

        let n = match read_result {
            Ok(0) => break,
            Err(_) => break,
            Ok(n) => {
                total_bytes_read += n as u64;
                if let Some(ref mut f) = stdin_log_file {
                    cc_log_write(f, format_args!("[{:>8.3}s] IN  ({} bytes)",
                        stdin_start.elapsed().as_secs_f64(), n));
                    let _ = f.flush();
                }
                n
            }
        };
        // Translate bare \r to \n (iTerm2 compat), skip if already \r\n
        let mut out = Vec::with_capacity(n);
        let chunk = &stdin_buf[..n];
        for i in 0..n {
            if chunk[i] == b'\r' {
                if i + 1 < n && chunk[i + 1] == b'\n' {
                    // \r\n pair: keep as-is (the \n will be written next iteration)
                    out.push(b'\r');
                } else {
                    // Bare \r: translate to \n
                    out.push(b'\n');
                }
            } else {
                out.push(chunk[i]);
            }
        }
        if write_stream.write_all(&out).is_err() { break; }
        if write_stream.flush().is_err() { break; }
    }

    // After stdin EOF, shut down the TCP write side so the server sees
    // EOF and can clean up.  Then emit %exit + ST to stdout like real
    // tmux's client does (tmux/client.c).
    stdin_closed.store(true, std::sync::atomic::Ordering::Release);
    let _ = write_stream.shutdown(std::net::Shutdown::Write);
    if let Some(ref mut f) = stdin_log_file {
        cc_log_write(f, format_args!("[{:>8.3}s] stdin closed (total_bytes_read={}), TCP write shut down",
            stdin_start.elapsed().as_secs_f64(), total_bytes_read));
        let _ = f.flush();
    }

    // Wait briefly for the reader thread to drain remaining responses,
    // then forcibly close.  The server may take up to 5s (its read timeout)
    // to notice the client is gone.
    let handle = reader_thread;
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done2 = done.clone();
    std::thread::spawn(move || {
        let _ = handle.join();
        done2.store(true, std::sync::atomic::Ordering::Release);
    });
    // Drain for up to 2 seconds, then exit
    for _ in 0..40 {
        if done.load(std::sync::atomic::Ordering::Acquire) { break; }
        std::thread::sleep(Duration::from_millis(50));
    }

    // Emit %exit and ST to stdout like real tmux's client does
    // (tmux/client.c). iTerm2 watches for %exit to leave tmux
    // integration mode cleanly.  ST (\x1b\\) terminates the DCS.
    // If the server's own %exit was the last line relayed, do not repeat it.
    let relayed = relayed_exit.lock().ok().and_then(|s| s.clone());
    control_mode_finish(mode, if relayed.is_some() { None } else { Some("%exit") });

    Ok(())
}

/// Print the control client's closing lines exactly once per process:
/// `exit_line` (when the server has not already sent its own %exit) and,
/// for `-CC`, the ST that ends the DCS. Returns false if another thread
/// already finished, so the caller must not exit or print again.
fn control_mode_finish(mode: u8, exit_line: Option<&str>) -> bool {
    static FINISHED: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
    let mut done = FINISHED.lock().unwrap_or_else(|e| e.into_inner());
    if *done {
        return false;
    }
    *done = true;
    let stdout = io::stdout();
    let mut out = stdout.lock();
    if let Some(l) = exit_line {
        let _ = out.write_all(l.as_bytes());
        let _ = out.write_all(b"\n");
    }
    if mode == 2 {
        let _ = out.write_all(b"\x1b\\");
    }
    let _ = out.flush();
    true
}

/// The command on a control client's command line failed before any server
/// took it: report it the way tmux does and exit 1.
///
/// tmux runs that command inside the server, so its failure is the reply to
/// it, a `%begin` / `%error` block flagged 0 (not from the client's stdin),
/// followed by `%exit`, all on stdout and nothing on stderr (issue #857).
/// psmux decides these failures in the client, which used to write
/// `psmux: can't find session: X` to stderr and leave stdout empty, so a
/// control client never saw the reply it was waiting for.
///
/// Outside control mode the message goes to stderr as before, with
/// `stderr_prefix` in front of it.
fn command_line_error_exit(control_mode: u8, stderr_prefix: &str, msg: &str) -> ! {
    if control_mode == 0 {
        eprintln!("{}{}", stderr_prefix, msg);
        std::process::exit(1);
    }
    let ts = jiff::Timestamp::now().as_second();
    let mut block = String::new();
    if control_mode == 2 {
        block.push_str("\x1bP1000p");
    }
    block.push_str(&crate::control::format_initial_begin(ts, 1));
    block.push('\n');
    block.push_str(msg);
    block.push('\n');
    block.push_str(&crate::control::format_initial_error(ts, 1));
    block.push('\n');
    {
        let stdout = io::stdout();
        let mut out = stdout.lock();
        let _ = out.write_all(block.as_bytes());
        let _ = out.flush();
    }
    control_mode_finish(control_mode, Some("%exit"));
    std::process::exit(1);
}

/// show-buffer and save-buffer with a `-b` name no buffer has: the server
/// answers with exactly this line, which tmux reports as an error with exit 1
/// (cmd-save-buffer.c:92). The whole reply is compared, so a buffer whose own
/// text starts with `ERROR:` is still printed.
fn exit_on_missing_buffer(resp: &str, name: Option<&str>) {
    if let Some(name) = name {
        if resp.trim_end_matches(['\r', '\n']) == format!("ERROR: no buffer {}", name) {
            eprintln!("psmux: no buffer {}", name);
            std::process::exit(1);
        }
    }
}

/// The buffer in the server's `show-buffer` reply. The reply ends with one
/// line break of its own, which is not the buffer's: tmux writes the buffer
/// exactly, with no line break added, for both `show-buffer` and
/// `save-buffer` (cmd-save-buffer.c:108 and :115).
fn buffer_from_show_reply(resp: &str) -> &str {
    resp.strip_suffix('\n').unwrap_or(resp)
}

/// Returns `true` when stdout is a Windows console handle (ConPTY).
/// When stdout is a pipe (e.g. `ssh -T`), returns `false`.
#[cfg(windows)]
fn stdout_is_console() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(n: u32) -> *mut std::ffi::c_void;
        fn GetConsoleMode(h: *mut std::ffi::c_void, m: *mut u32) -> i32;
    }
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    unsafe {
        let handle = GetStdHandle(STD_OUTPUT_HANDLE);
        if handle.is_null() || handle == (-1isize as *mut std::ffi::c_void) {
            return false;
        }
        let mut mode: u32 = 0;
        // GetConsoleMode succeeds only for console handles (not pipes/files)
        GetConsoleMode(handle, &mut mode) != 0
    }
}

/// Returns `true` when the process appears to be running inside an SSH session.
#[cfg(windows)]
fn is_ssh_session() -> bool {
    env::var("SSH_CLIENT").is_ok()
        || env::var("SSH_CONNECTION").is_ok()
        || env::var("SSH_TTY").is_ok()
}

/// First sleep between `new-session` readiness probes, in milliseconds.
pub(crate) const READY_POLL_FIRST_MS: u64 = 1;
/// Ceiling the readiness poll backs off to, in milliseconds. This was the old
/// flat interval, kept as the ceiling so a genuinely slow start costs no more
/// wakeups than it used to.
pub(crate) const READY_POLL_MAX_MS: u64 = 20;

/// How long to sleep before the next `new-session` readiness probe, given the
/// previous sleep.
///
/// The sleep between probes is pure launch latency: whatever is left of it when
/// the session actually becomes usable is time the user waits for nothing. The
/// interval used to be a flat 20ms, which cost a measured ~19.6ms median on a
/// warm-claimed `new-session -d` whose server was already reachable at ~29.5ms
/// — 40% of the whole ~49ms launch spent asleep past the finish line, and it
/// quantised the launch time into visible 20ms steps (51 / 68 / 88 / 104ms
/// depending only on where the boundary happened to fall).
///
/// Doubling from 1ms up to that same ceiling keeps the early probes on the fast
/// paths (a warm claim is reachable in tens of ms) while the backoff stops a
/// slow cold start from turning into a poll storm against a server that is
/// still spawning its shell: reaching 1s of waiting costs ~55 probes rather
/// than the 50 the flat interval used.
/// The floor matters as much as the ceiling: doubling a zero stays zero, and a
/// zero sleep would turn this wait into a busy loop hammering a server that is
/// still trying to spawn its shell. The loop only ever feeds this its own
/// previous value, which starts at `READY_POLL_FIRST_MS`, so zero is
/// unreachable today — clamping keeps it unreachable if a future caller starts
/// the ramp somewhere else.
pub(crate) fn next_ready_poll_step_ms(prev_ms: u64) -> u64 {
    prev_ms
        .max(READY_POLL_FIRST_MS)
        .saturating_mul(2)
        .min(READY_POLL_MAX_MS)
}

/// Decide whether a detached-session readiness probe's `list-windows` reply
/// means the initial window exists. A non-empty body is >0 windows (the
/// tmux-text form is "" for zero windows) — EXCEPT a protocol-level error
/// reply, which is also non-empty. The startup .key write can race the
/// client's read, so the server may answer with an "ERROR: ..." auth failure;
/// that must NOT be mistaken for a ready window list.
fn detached_list_windows_ready(resp: &str) -> bool {
    let t = resp.trim();
    !t.is_empty() && !t.starts_with("ERROR:")
}

#[cfg(test)]
mod readiness_tests {
    use super::detached_list_windows_ready;

    #[test]
    fn nonempty_window_list_is_ready() {
        assert!(detached_list_windows_ready("0: bash* (1 panes) [80x24]\n"));
    }

    #[test]
    fn empty_reply_is_not_ready() {
        assert!(!detached_list_windows_ready(""));
        assert!(!detached_list_windows_ready("   \n"));
    }

    #[test]
    fn auth_error_reply_is_not_ready() {
        // The key read can race the server's .key write; an auth failure is
        // a non-empty reply but is NOT a ready window list.
        assert!(!detached_list_windows_ready("ERROR: Invalid session key\n"));
    }
}

#[cfg(test)]
mod sbai_7120_tests {
    use super::build_send_paste_control;

    #[test]
    fn send_paste_cli_forwards_one_base64_frame() {
        let args = vec!["send-paste", "IGxpbmUgb25lXG5saW5lIHR3byA="];

        assert_eq!(
            build_send_paste_control(&args).unwrap(),
            "send-paste IGxpbmUgb25lXG5saW5lIHR3byA=\n",
        );
    }

    #[test]
    fn send_paste_cli_rejects_missing_or_non_base64_payload() {
        assert!(build_send_paste_control(&["send-paste"]).is_err());
        assert!(build_send_paste_control(&["send-paste", "not base64"]).is_err());
        assert!(build_send_paste_control(&["send-paste", "YQ==", "Yg=="]).is_err());
        assert!(build_send_paste_control(&["send-paste", "-t"]).is_err());
    }

    #[test]
    fn send_paste_cli_preserves_optional_target_syntax() {
        assert_eq!(
            build_send_paste_control(&["send-paste", "-t", "dev:0.1", "YQ=="]).unwrap(),
            "send-paste YQ==\n",
        );
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_issue627_unqualified_targets.rs"]
mod tests_issue627_unqualified_targets;

#[cfg(test)]
#[path = "../tests-rs/test_issue1078_ambiguous_bare_ids.rs"]
mod tests_issue1078_ambiguous_bare_ids;

#[cfg(test)]
#[path = "../tests-rs/test_ready_poll_backoff.rs"]
mod tests_ready_poll_backoff;

#[cfg(test)]
#[path = "../tests-rs/test_issue830_show_buffer_newline.rs"]
mod tests_issue830_show_buffer_newline;

#[cfg(test)]
#[path = "../tests-rs/test_cc_debug_log_optin.rs"]
mod tests_cc_debug_log_optin;

#[cfg(test)]
#[path = "../tests-rs/test_issue1080_client_features_flag.rs"]
mod tests_issue1080_client_features_flag;
