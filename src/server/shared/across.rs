//! Moves between two sessions of the shared server (#798 stage 2, round 23).
//!
//! move-window, swap-window, join-pane, move-pane, swap-pane and break-pane
//! whose `-s` and `-t` name two different sessions of this server. In tmux a
//! window is a server object and a session only links it, so these commands
//! work between any two sessions of one server (cmd-move-window.c,
//! cmd-swap-window.c, cmd-join-pane.c, cmd-swap-pane.c, cmd-break-pane.c).
//! psmux keeps a session's windows in its own `AppState`; a window owns its
//! ConPTYs and every pane keeps its id (ids are server wide in the shared
//! server), so moving the `Window` value from one `AppState` to another, on
//! the loop thread, is the whole move. No tunnel, no proxy pane.
//!
//! How, with the least new code: the loop takes the source window out of the
//! source session ("away") and lends it to the destination session ("home",
//! the session `-t` names) at a free index past every window it has. The
//! request then runs in home through home's own copied arm, unchanged, with
//! its source rewritten to the lent window's `@id` (window commands) or the
//! pane's `%id` (pane commands). So flags, errors, hooks, `-P` formats,
//! selection and sizes are exactly what the command does inside one session.
//! Afterwards the loop settles where each window lives:
//!
//! * move-window that succeeded: the window stays in home (tmux
//!   server_link_window + server_unlink_window); away loses it.
//! * swap-window that succeeded: home's window that was swapped into the lent
//!   window's place goes to away, into the source window's index.
//! * anything else (join-pane, move-pane, swap-pane, break-pane, and every
//!   refusal): the lent window goes back to away exactly where it was, unless
//!   the command took its last pane, in which case away loses it.
//!
//! A session that loses its last window ends, as tmux destroys a session
//! whose last winlink goes (session_detach, server_destroy_session_group).
//! It fires `window-unlinked` in away, `window-linked` in home for a moved
//! window, and the control clients of both hear `%window-close` /
//! `%window-add` from the window list diff (`control::sync_window_changes`).
//!
//! Two sessions of one group share their windows: a pane command between them
//! runs inside the group with both ends local; move-window and swap-window
//! between them are tmux's "sessions are grouped" refusals.
//!
//! link-window and unlink-window (one window shown by two sessions that are
//! not grouped) are NOT here: they need one window in two `AppState`s at once
//! (stage 3, the window slab), and stay refused.

use std::collections::BTreeMap;
use std::sync::mpsc;
use std::time::Instant;

use super::{run_in, Flow, Groups, ServerBuffers, ServerIds, Session};
use crate::server::shared::route;
use crate::types::{AppState, CtrlReq, TempTarget, Window, NO_LAST_WINDOW};

/// The cross session commands, by what settles afterwards.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    MoveWindow,
    SwapWindow,
    SwapPane,
    JoinPane { same_window: bool },
    BreakPane,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::MoveWindow => "move-window",
            Kind::SwapWindow => "swap-window",
            Kind::SwapPane => "swap-pane",
            Kind::JoinPane { same_window: false } => "join-pane",
            Kind::JoinPane { same_window: true } => "move-pane",
            Kind::BreakPane => "break-pane",
        }
    }

    /// Whether the source is a pane (`%id`) rather than a window (`@id`).
    pub fn moves_a_pane(self) -> bool {
        matches!(self, Kind::SwapPane | Kind::JoinPane { .. } | Kind::BreakPane)
    }
}

/// A request's kind and its raw `-s` and `-t`, when it is one of the moves.
/// move-window `-r` renumbers one session and names no source.
pub(crate) fn ends(req: &CtrlReq) -> Option<(Kind, Option<String>, Option<String>)> {
    match req {
        CtrlReq::MoveWindow { src, dst, renumber, .. } if !*renumber => Some((Kind::MoveWindow, src.clone(), dst.clone())),
        CtrlReq::SwapWindow { src, dst, .. } => Some((Kind::SwapWindow, src.clone(), Some(dst.clone()))),
        CtrlReq::SwapPaneSrcDst { src, dst, .. } => Some((Kind::SwapPane, src.clone(), Some(dst.clone()))),
        CtrlReq::BreakPaneReq { req, .. } => Some((Kind::BreakPane, req.src.clone(), req.dst.clone())),
        // join-pane's -t was resolved in the session it runs in (the router
        // moves a join-pane line to the session its -t names).
        CtrlReq::JoinPane { src_raw, same_window, .. } => {
            Some((Kind::JoinPane { same_window: *same_window }, src_raw.clone(), None))
        }
        _ => None,
    }
}

/// The cross session move commands, by every name tmux accepts.
const COMMANDS: &[&str] = &[
    "move-window", "movew", "swap-window", "swapw", "swap-pane", "swapp",
    "join-pane", "joinp", "move-pane", "movep", "break-pane", "breakp",
];

/// A move command line that a hook, binding, menu or the prompt of session
/// `own` runs, whose `-t` names another session (`commands::decide_other_session`
/// moved it there): the line to send to `own`'s OWN listener instead, its
/// source spelled out when it gave none. tmux reads a missing `-s` as the
/// current window or pane of the session the command runs from (join-pane:
/// the marked pane first), never of the session `-t` names; sent on to that
/// session as it was, the line moved that session's own window. None for any
/// other line.
pub(crate) fn with_own_source(line: &str, own: &str, marked: Option<usize>) -> Option<String> {
    let mut words = crate::commands::parse_command_line(line);
    let name = words.first()?.clone();
    if !COMMANDS.contains(&name.as_str()) {
        return None;
    }
    if !super::super::moves::flag_values(&words).iter().any(|(f, _)| *f == 's') {
        let joins = matches!(name.as_str(), "join-pane" | "joinp" | "move-pane" | "movep");
        let source = match marked {
            Some(id) if joins => format!("%{}", id),
            _ => format!("={}:", own),
        };
        words.insert(1, "-s".to_string());
        words.insert(2, source);
    }
    Some(crate::command_alias::command_line(&words))
}

/// `spec` without its session part, for the session it names: `B:1.2` is
/// `:1.2`, `=B:` and a whole `$3` are `:`. A spec without a session part is
/// returned as it is.
pub(crate) fn local_spec(spec: &str) -> String {
    if super::super::moves::session_part(spec).is_none() {
        return spec.to_string();
    }
    match spec.trim().split_once(':') {
        Some((_, rest)) => format!(":{}", rest),
        None => ":".to_string(),
    }
}

/// True when a local window spec names no window (`:`, empty): the session's
/// current window for a source, a free index for a move's destination.
pub(crate) fn names_no_window(local: &str) -> bool {
    let t = local.trim();
    t.is_empty() || t == ":"
}

/// The id a bare `%N` or `@N` spec names, with whether it is a pane.
fn bare_id(spec: &str) -> Option<(route::IdKind, usize)> {
    let t = crate::cli::strip_exact_match_prefix(spec.trim());
    if let Some(n) = t.strip_prefix('%') {
        return n.parse().ok().map(|id| (route::IdKind::Pane, id));
    }
    if let Some(n) = t.strip_prefix('@') {
        return n.parse().ok().map(|id| (route::IdKind::Window, id));
    }
    None
}

/// The first index from `base-index` up that no window holds: where tmux puts
/// a window moved with no index (`-1 - base-index`, session_attach).
pub(crate) fn first_free_index(app: &AppState) -> usize {
    app.next_window_index()
}

/// Where `take` took a window from, to put one back or settle the loss.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Taken {
    pub pos: usize,
    pub active: usize,
    pub last: usize,
}

/// Take the window at `pos` out of `app` for a lend. Its index stays in
/// `window_indices` (one more entry than windows) until `put_back` or
/// `settle_loss`; nothing else in `app` moves.
pub(crate) fn take(app: &mut AppState, pos: usize) -> Option<(Window, Taken)> {
    if pos >= app.windows.len() {
        return None;
    }
    if !app.window_indices_valid() {
        let base = app.window_base_index;
        app.window_indices = (0..app.windows.len()).map(|i| i + base).collect();
    }
    let window = app.windows.remove(pos);
    Some((window, Taken { pos, active: app.active_idx, last: app.last_window_idx }))
}

/// Lend `window` to `app` at a free index past every window it has. Its id
/// goes into the control clients' last seen list, so the lend itself is not
/// announced (`unlend_id` takes it out again). Returns the index.
pub(crate) fn lend_in(app: &mut AppState, window: Window) -> usize {
    if !app.window_indices_valid() && !app.windows.is_empty() {
        let base = app.window_base_index;
        app.window_indices = (0..app.windows.len()).map(|i| i + base).collect();
    }
    if app.windows.is_empty() {
        app.window_indices.clear();
    }
    let idx = app.alloc_window_index();
    let id = window.id;
    app.windows.push(window);
    app.window_indices.push(idx);
    if let Some(seen) = app.control_windows_seen.as_mut() {
        seen.ids.push(id);
    }
    idx
}

/// After the request: forget the lent id in the last seen list (a window that
/// stayed is then announced as added, one that left is not announced), and
/// take the window `id` back out of `app` when it is to go to the other
/// session. `active` / `last` are `app`'s before the lend: a current or last
/// window that leaves goes back to them.
pub(crate) fn unlend_id(app: &mut AppState, lent: usize, id: Option<usize>, active: usize, last: usize) -> Option<Window> {
    if let Some(seen) = app.control_windows_seen.as_mut() {
        seen.ids.retain(|i| *i != lent);
    }
    let pos = app.windows.iter().position(|w| Some(w.id) == id)?;
    let window = app.windows.remove(pos);
    if app.window_indices.len() == app.windows.len() + 1 {
        app.window_indices.remove(pos);
    }
    if app.active_idx == pos {
        app.active_idx = active.min(app.windows.len().saturating_sub(1));
    } else if app.active_idx > pos {
        app.active_idx -= 1;
    }
    if app.last_window_idx == pos {
        app.last_window_idx = if last < app.windows.len() { last } else { NO_LAST_WINDOW };
    } else if app.last_window_idx != NO_LAST_WINDOW && app.last_window_idx > pos {
        app.last_window_idx -= 1;
    }
    if app.last_window_idx == app.active_idx {
        app.last_window_idx = NO_LAST_WINDOW;
    }
    Some(window)
}

/// Put `window` where `taken` came from, with the current and last window as
/// they were; `select` (swap-window -d, tmux session_select(src, wl_src->idx))
/// makes that slot current.
pub(crate) fn put_back(app: &mut AppState, taken: &Taken, window: Window, select: bool) {
    let pos = taken.pos.min(app.windows.len());
    app.windows.insert(pos, window);
    app.active_idx = taken.active.min(app.windows.len() - 1);
    app.last_window_idx = taken.last;
    if select && app.active_idx != pos {
        app.last_window_idx = app.active_idx;
        app.active_idx = pos;
    }
}

/// The session lost the window `taken` came from (moved away, or its last pane
/// was taken): remove its index, renumber when `renumber-windows` is on and
/// `renumber` allows it, and pick the current window as tmux session_detach
/// does when the current one went: the last window, else the previous, else
/// the next. False when the session has no window left.
pub(crate) fn settle_loss(app: &mut AppState, taken: &Taken, renumber: bool) -> bool {
    let pos = taken.pos;
    let before = app.windows.len() + 1;
    app.active_idx = taken.active;
    app.last_window_idx = taken.last;
    let keep = app.renumber_windows;
    if !renumber {
        app.renumber_windows = false;
    }
    app.on_window_removed(pos);
    app.renumber_windows = keep;
    if app.windows.is_empty() {
        app.active_idx = 0;
        app.last_window_idx = NO_LAST_WINDOW;
        return false;
    }
    if taken.active == pos {
        let last = taken.last;
        if last != NO_LAST_WINDOW && last != pos && last < before {
            app.active_idx = if last > pos { last - 1 } else { last };
            app.last_window_idx = NO_LAST_WINDOW;
        } else if pos > 0 {
            app.active_idx = pos - 1;
        } else {
            app.active_idx = 0;
        }
    } else if taken.active > pos {
        app.active_idx = taken.active - 1;
    }
    app.active_idx = app.active_idx.min(app.windows.len() - 1);
    if app.last_window_idx == app.active_idx {
        app.last_window_idx = NO_LAST_WINDOW;
    }
    true
}

/// The window and (for a pane command) pane a local source spec names in
/// `app`: its Vec position, the window id and the pane id.
pub(crate) fn resolve_source(app: &AppState, kind: Kind, local: &str) -> Result<(usize, usize, Option<usize>), String> {
    if app.windows.is_empty() {
        return Err(if kind.moves_a_pane() { "can't find pane".into() } else { "can't find window".into() });
    }
    let active = app.active_idx.min(app.windows.len() - 1);
    if kind.moves_a_pane() {
        let spec = if names_no_window(local) { "" } else { local };
        let (pos, path) = crate::window_ops::resolve_pane_spec(app, spec)?;
        let pane = crate::tree::get_active_pane_id(&app.windows[pos].root, &path)
            .ok_or_else(|| format!("can't find pane: {}", local))?;
        return Ok((pos, app.windows[pos].id, Some(pane)));
    }
    let pos = if names_no_window(local) {
        active
    } else {
        app.resolve_window_spec(local, false)?
            .pos()
            .ok_or_else(|| format!("can't find window: {}", local))?
    };
    Ok((pos, app.windows[pos].id, None))
}

/// The reply half of a rewritten request: forwards the arm's answer to the
/// caller and says whether the command succeeded.
type Forward = Box<dyn FnOnce() -> bool>;

/// The request again, its source now `source` (`@id` / `%id`) and its
/// destination `dest` (a local spec, or None), answering through a channel of
/// the loop's own whose answer `Forward` passes on.
fn rewrite(req: CtrlReq, source: &str, dest: Option<String>) -> Option<(CtrlReq, Forward)> {
    fn unit(resp: mpsc::Sender<Result<(), String>>) -> (mpsc::Sender<Result<(), String>>, Forward) {
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        let f: Forward = Box::new(move || match rx.try_recv() {
            Ok(r) => {
                let ok = r.is_ok();
                let _ = resp.send(r);
                ok
            }
            Err(_) => false,
        });
        (tx, f)
    }
    Some(match req {
        CtrlReq::MoveWindow { detach, kill, renumber, after, before, resp, .. } => {
            let (tx, f) = unit(resp);
            (CtrlReq::MoveWindow { src: Some(source.to_string()), dst: dest, detach, kill, renumber, after, before, resp: tx }, f)
        }
        CtrlReq::SwapWindow { detach, resp, dst, .. } => {
            let (tx, f) = unit(resp);
            (CtrlReq::SwapWindow { src: Some(source.to_string()), dst: dest.unwrap_or(dst), detach, resp: tx }, f)
        }
        CtrlReq::SwapPaneSrcDst { detach, resp, dst, .. } => {
            let (tx, f) = unit(resp);
            (CtrlReq::SwapPaneSrcDst { src: Some(source.to_string()), dst: dest.unwrap_or(dst), detach, resp: tx }, f)
        }
        CtrlReq::JoinPane { dst, horizontal, detach, before, resp, same_window, size, .. } => {
            let (tx, f) = unit(resp);
            let src = TempTarget {
                pane: source.trim_start_matches('%').parse().ok(),
                pane_is_id: true,
                ..Default::default()
            };
            (
                CtrlReq::JoinPane { src_raw: Some(source.to_string()), src, dst, horizontal, detach, before, resp: tx, same_window, size },
                f,
            )
        }
        CtrlReq::BreakPaneReq { mut req, print, resp } => {
            let (tx, rx) = mpsc::channel::<Result<String, String>>();
            let f: Forward = Box::new(move || match rx.try_recv() {
                Ok(r) => {
                    let ok = r.is_ok();
                    let _ = resp.send(r);
                    ok
                }
                Err(_) => false,
            });
            req.src = Some(source.to_string());
            req.dst = dest;
            (CtrlReq::BreakPaneReq { req, print, resp: tx }, f)
        }
        _ => return None,
    })
}

/// Answer a move that cannot run: its reply gets the error, and session `sid`
/// (where it was asked) shows it on the status line, as the arm would.
fn refuse(sessions: &mut BTreeMap<usize, Session>, sid: usize, req: CtrlReq, name: &str, msg: String) {
    if let Some(s) = sessions.get_mut(&sid) {
        s.app.status_message = Some((format!("{}: {}", name, msg), Instant::now(), None));
        s.lp.state_dirty = true;
    }
    match req {
        CtrlReq::MoveWindow { resp, .. }
        | CtrlReq::SwapWindow { resp, .. }
        | CtrlReq::SwapPaneSrcDst { resp, .. }
        | CtrlReq::JoinPane { resp, .. } => {
            let _ = resp.send(Err(msg));
        }
        CtrlReq::BreakPaneReq { resp, .. } => {
            let _ = resp.send(Err(msg));
        }
        _ => {}
    }
}

/// True when a join-pane's `-t` names a floating pane of `app`: by `%id`, or
/// by the index list-panes shows it at (after the window's tiled panes).
pub(crate) fn join_target_is_float(app: &AppState, dst: &TempTarget) -> bool {
    let Some(p) = dst.pane else { return false };
    if dst.pane_is_id {
        return app.windows.iter().any(|w| w.floating.iter().any(|f| f.id == p));
    }
    let pos = if let Some(w) = dst.win {
        if dst.win_is_id { app.windows.iter().position(|x| x.id == w) } else { app.win_pos(w) }
    } else if let Some(ref n) = dst.win_name {
        app.windows.iter().position(|x| x.name == *n)
    } else {
        Some(app.active_idx)
    };
    let Some(win) = pos.and_then(|pos| app.windows.get(pos).map(|w| (pos, w))) else { return false };
    let (pos, win) = win;
    float_slot(p, app.pane_base_index_of(pos), crate::tree::pane_paths(&win.root).len(), win.floating.len())
}

/// Whether pane index `p` (as #{pane_index} shows it, `base` being
/// pane-base-index) is one of a window's `floats` floating panes, which
/// list-panes numbers after its `tiled` tiled panes.
pub(crate) fn float_slot(p: usize, base: usize, tiled: usize, floats: usize) -> bool {
    p.checked_sub(base).is_some_and(|i| i >= tiled && i < tiled + floats)
}

/// The request with both ends made local, to run in the one session (or
/// group) that holds both.
fn localized(req: CtrlReq) -> CtrlReq {
    let l = |s: Option<String>| s.map(|s| local_spec(&s));
    match req {
        CtrlReq::MoveWindow { src, dst, detach, kill, renumber, after, before, resp } => {
            CtrlReq::MoveWindow { src: l(src), dst: l(dst), detach, kill, renumber, after, before, resp }
        }
        CtrlReq::SwapWindow { src, dst, detach, resp } => CtrlReq::SwapWindow { src: l(src), dst: local_spec(&dst), detach, resp },
        CtrlReq::SwapPaneSrcDst { src, dst, detach, resp } => {
            CtrlReq::SwapPaneSrcDst { src: l(src), dst: local_spec(&dst), detach, resp }
        }
        CtrlReq::JoinPane { src_raw, src, dst, horizontal, detach, before, resp, same_window, size } => {
            let src_raw = l(src_raw);
            let src = match src_raw.as_deref() {
                Some(r) => TempTarget::from_parsed(&crate::cli::parse_target(r)),
                None => src,
            };
            CtrlReq::JoinPane { src_raw, src, dst, horizontal, detach, before, resp, same_window, size }
        }
        CtrlReq::BreakPaneReq { mut req, print, resp } => {
            req.src = l(req.src);
            req.dst = l(req.dst);
            CtrlReq::BreakPaneReq { req, print, resp }
        }
        other => other,
    }
}

/// The session `raw` names, among the server's sessions: its session part, or
/// for a bare `%N` / `@N` the session holding that id (`own` first, ids are
/// server wide), else `own`. None for a session part that names no session:
/// the request is then left to its arm, as before this step.
fn session_of(sessions: &BTreeMap<usize, Session>, groups: &Groups, own: usize, raw: Option<&str>) -> Option<usize> {
    let Some(raw) = raw else { return Some(own) };
    if let Some(part) = super::super::moves::session_part(raw) {
        // The CLI names a session by its registry base (`<ns>__name`).
        let bases: Vec<(usize, String)> = sessions.iter().map(|(k, s)| (*k, s.app.port_file_base())).collect();
        let refs: Vec<route::SessionRef<'_>> = sessions
            .iter()
            .zip(bases.iter())
            .map(|((k, s), (_, base))| route::SessionRef { sid: *k, name: &s.app.session_name, base })
            .collect();
        return route::find_session(&part, &refs);
    }
    let Some((kind, id)) = bare_id(raw) else { return Some(own) };
    let holds = |k: usize| {
        sessions.get(&groups.holder_of(k)).is_some_and(|s| match kind {
            route::IdKind::Pane => crate::tree::find_pane_by_id_global(&s.app, id).is_some(),
            route::IdKind::Window => s.app.windows.iter().any(|w| w.id == id),
        })
    };
    if holds(own) {
        return Some(own);
    }
    Some(sessions.keys().copied().find(|k| *k != own && holds(*k)).unwrap_or(own))
}

/// Size the session's windows for its clients and redraw it.
fn refresh(app: &mut AppState, lp: &mut super::SessionLoop) {
    crate::resize_window::refresh_dynamic_window_sizes(app);
    crate::tree::resize_all_panes(app);
    lp.state_dirty = true;
    lp.meta_dirty = true;
}

fn fire(app: &mut AppState, event: &str) {
    let cmds: Vec<String> = app.hooks.get(event).cloned().unwrap_or_default();
    if !cmds.is_empty() {
        crate::commands::run_hook_commands(app, &cmds);
    }
}

/// A move request for session `sid` whose two ends are in two different
/// sessions of this server, done here (see the module comment). Returns the
/// request for `sid`'s own handler when it is not one, or None when it was
/// answered.
#[allow(clippy::too_many_arguments)]
pub(super) fn move_across(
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
    // A command whose -t resolved to a window or pane of the session it was
    // sent to comes wrapped with that target (connection.rs TargetedSender).
    // A move reads its two raw ends itself, so the wrapper is dropped when
    // the move crosses sessions (it names the wrong session then), and kept
    // when the request goes on to its own session's arm.
    let (wrapper, req) = match req {
        CtrlReq::Targeted(t, inner) if ends(&inner).is_some() => (Some(t), *inner),
        other => (None, other),
    };
    let unchanged = |req: CtrlReq| match wrapper.clone() {
        Some(t) => CtrlReq::Targeted(t, Box::new(req)),
        None => req,
    };
    let Some((kind, src_raw, dst_raw)) = ends(&req) else { return Some(unchanged(req)) };
    let (Some(away), Some(home)) = (
        session_of(sessions, groups, sid, src_raw.as_deref()),
        session_of(sessions, groups, sid, dst_raw.as_deref()),
    ) else {
        return Some(unchanged(req));
    };
    if away == sid && home == sid {
        return Some(unchanged(req));
    }
    let name = kind.name();
    let same_group = groups.of(away).is_some_and(|g| g.members.contains(&home));
    if away == home || same_group {
        if away != home && matches!(kind, Kind::MoveWindow) {
            refuse(sessions, sid, req, name, "sessions are grouped".to_string());
            return None;
        }
        if away != home && matches!(kind, Kind::SwapWindow) {
            refuse(sessions, sid, req, name, "can't move window, sessions are grouped".to_string());
            return None;
        }
        // One window list holds both ends: the arm of the session -t names
        // runs it, both ends local.
        let req = localized(req);
        let flow = run_in(sessions, groups, home, ids, bufs, ns, true, |app, lp| {
            super::super::dispatch::dispatch(app, lp, req, pty_system)
        });
        if flow == Some(Flow::EndSession) {
            ended.push((home, "panic"));
        }
        return None;
    }

    // A join into a floating pane of another session is refused before
    // anything moves, with the default mode's cross session check's message
    // (cross_session::validate_join_target, #868); the copied arm only knows
    // tiled panes and answered "can't find pane".
    if let CtrlReq::JoinPane { dst, .. } = &req {
        let held = super::lend(sessions, groups, home);
        let float = sessions.get(&home).is_some_and(|s| join_target_is_float(&s.app, dst));
        super::unlend(sessions, home, held);
        if float {
            refuse(sessions, sid, req, name, "size or position can't split a floating pane".to_string());
            return None;
        }
    }

    // Find the source in away (with its group's windows, when grouped).
    let src_local = src_raw.as_deref().map(local_spec).unwrap_or_default();
    let held = super::lend(sessions, groups, away);
    let found = sessions.get(&away).map(|s| resolve_source(&s.app, kind, &src_local));
    super::unlend(sessions, away, held);
    let (pos, win_id, pane_id) = match found {
        Some(Ok(f)) => f,
        Some(Err(msg)) => {
            refuse(sessions, sid, req, name, msg);
            return None;
        }
        None => return Some(unchanged(req)),
    };

    // What home must know before the lend: a destination that names no window
    // is the first free index (tmux), the window a swap-window trades, and
    // where home's current and last window were.
    let dst_local = dst_raw.as_deref().map(local_spec);
    let held = super::lend(sessions, groups, home);
    let before_home = sessions.get(&home).map(|s| {
        let app = &s.app;
        let free = first_free_index(app);
        let swapped = match (kind, dst_local.as_deref()) {
            (Kind::SwapWindow, Some(d)) => app.resolve_window_spec(d, false).ok().and_then(|t| t.pos()).map(|p| app.windows[p].id),
            _ => None,
        };
        (free, swapped, app.active_idx, app.last_window_idx)
    });
    super::unlend(sessions, home, held);
    let Some((free, swapped, home_active, home_last)) = before_home else { return Some(unchanged(req)) };
    let dest = match kind {
        Kind::MoveWindow => Some(match dst_local {
            Some(d) if !names_no_window(&d) => d,
            _ => free.to_string(),
        }),
        Kind::BreakPane => match (&req, dst_local) {
            (_, Some(d)) if !names_no_window(&d) => Some(d),
            (CtrlReq::BreakPaneReq { req: b, .. }, _) if b.after || b.before => None,
            _ => Some(free.to_string()),
        },
        Kind::SwapWindow | Kind::SwapPane => dst_local,
        Kind::JoinPane { .. } => None,
    };
    let source = match pane_id {
        Some(p) if kind.moves_a_pane() => format!("%{}", p),
        _ => format!("@{}", win_id),
    };
    let detach = match &req {
        CtrlReq::SwapWindow { detach, .. } => *detach,
        _ => false,
    };
    let src_given = src_raw.is_some();
    let Some((req, forward)) = rewrite(req, &source, dest) else { return None };

    // Take the window out of away and lend it to home.
    let mut taken: Option<(Window, Taken)> = None;
    let mut parked: Option<Parked> = None;
    run_in(sessions, groups, away, ids, bufs, ns, false, |app, _lp| {
        parked = park_if_current(app, pos);
        taken = take(app, pos);
        Ok(Flow::Continue)
    });
    let Some((window, taken)) = taken else {
        let _ = forward();
        return None;
    };
    let mut lent_window = Some(window);
    run_in(sessions, groups, home, ids, bufs, ns, false, |app, _lp| {
        if let Some(w) = lent_window.take() {
            lend_in(app, w);
        }
        Ok(Flow::Continue)
    });

    // Run it in home, by home's own arm.
    let flow = run_in(sessions, groups, home, ids, bufs, ns, true, |app, lp| {
        super::super::dispatch::dispatch(app, lp, req, pty_system)
    });
    let ok = forward();
    if flow == Some(Flow::EndSession) {
        ended.push((home, "panic"));
    }

    // Settle: which window, if any, goes (back) to away.
    let returning = match (kind, ok) {
        (Kind::MoveWindow, true) => None,
        (Kind::SwapWindow, true) => swapped,
        _ => Some(win_id),
    };
    let kept_moved = matches!(kind, Kind::MoveWindow) && ok;
    let mut back: Option<Window> = None;
    run_in(sessions, groups, home, ids, bufs, ns, true, |app, lp| {
        back = unlend_id(app, win_id, returning, home_active, home_last);
        if kept_moved {
            fire(app, "window-linked");
        }
        refresh(app, lp);
        Ok(Flow::Continue)
    });
    let lost = back.is_none();
    let renumber = !(matches!(kind, Kind::MoveWindow) && src_given);
    let flow = run_in(sessions, groups, away, ids, bufs, ns, true, |app, lp| {
        let mut left = true;
        match back.take() {
            Some(w) => put_back(app, &taken, w, matches!(kind, Kind::SwapWindow) && detach),
            None => left = settle_loss(app, &taken, renumber),
        }
        if left {
            settle_parked(app, parked.take());
        }
        if lost {
            fire(app, "window-unlinked");
        }
        if !left {
            return Ok(Flow::EndSession);
        }
        refresh(app, lp);
        Ok(Flow::Continue)
    });
    // A pane's pipe and a parked clock mode are kept per session, beside
    // the windows; they go with the panes that changed session (round 24),
    // before a session left with no window ends and drops its state.
    carry_pane_state(sessions, groups, away, home);
    if let Some(s) = sessions.get_mut(&groups.holder_of(home)) {
        adopt_parked_clock(&mut s.app);
    }
    if flow == Some(Flow::EndSession) && !ended.iter().any(|(e, _)| *e == away) {
        // tmux: the session's last window went, so the session goes.
        ended.push((away, "exit-empty"));
    }
    None
}

/// What psmux keeps for a pane in its session's `AppState` rather than on
/// the pane: its `pipe-pane` (`pipe_panes`) and a clock mode parked while
/// another pane has focus (`clock_panes`). tmux keeps both on the pane
/// (`wp->pipe_fd`, `wp->modes`), so they follow it to another session. A
/// parked copy mode is the pane's own `copy_state` and moves with it already.
/// Moves every entry whose pane `a` no longer shows and `b` does, and back.
pub(crate) fn carry_pane_state(sessions: &mut BTreeMap<usize, Session>, groups: &Groups, a: usize, b: usize) {
    if a == b {
        return;
    }
    // A group's windows sit with its holder between requests.
    let shows = |sessions: &BTreeMap<usize, Session>, sid: usize, pane: usize| {
        sessions
            .get(&groups.holder_of(sid))
            .is_some_and(|s| crate::tree::find_pane_by_id_global(&s.app, pane).is_some())
    };
    for (from, to) in [(a, b), (b, a)] {
        let Some(src) = sessions.get(&from) else { continue };
        let mut gone: Vec<usize> = src.app.pipe_panes.iter().map(|p| p.pane_id).chain(src.app.clock_panes.iter().copied()).collect();
        gone.sort_unstable();
        gone.dedup();
        gone.retain(|id| !shows(sessions, from, *id) && shows(sessions, to, *id));
        if gone.is_empty() || !sessions.contains_key(&to) {
            continue;
        }
        let Some(mut src) = sessions.remove(&from) else { continue };
        if let Some(dst) = sessions.get_mut(&to) {
            carry_entries(&mut src.app, &mut dst.app, &gone);
        }
        sessions.insert(from, src);
    }
}

/// The focused pane's mode, parked on it before its window leaves the
/// session for a lend (round 24). psmux keeps the focused pane's copy or
/// clock mode in `AppState` (`app.mode`), not on the pane, so a window taken
/// away with its focused pane in copy mode left that mode behind, on
/// whichever pane got the focus next.
pub(crate) struct Parked {
    pane: usize,
    copy: bool,
    clock: bool,
}

/// Before `take(app, pos)`: when `pos` is the current window and its focused
/// pane is in copy or clock mode, park the mode on the pane (its
/// `copy_state`, or `clock_panes`), as a focus change does
/// (`copy_mode::switch_focus_keeping_modes`). None when nothing was parked.
pub(crate) fn park_if_current(app: &mut AppState, pos: usize) -> Option<Parked> {
    if pos != app.active_idx {
        return None;
    }
    let pane = crate::copy_mode::active_pane_id(app)?;
    let copy = app.mode.in_copy();
    let clock = matches!(app.mode, crate::types::Mode::ClockMode);
    if !copy && !clock {
        return None;
    }
    if copy {
        crate::copy_mode::save_copy_state_to_pane(app);
    }
    if clock {
        if !app.clock_panes.contains(&pane) {
            app.clock_panes.push(pane);
        }
        app.mode = crate::types::Mode::Passthrough;
    }
    Some(Parked { pane, copy, clock })
}

/// After the window came back or was settled: when the same pane still has
/// the focus, the mode goes back to being its live one, exactly as before;
/// otherwise the pane that has the focus now takes its own mode (or none).
pub(crate) fn settle_parked(app: &mut AppState, parked: Option<Parked>) {
    let Some(p) = parked else { return };
    if crate::copy_mode::active_pane_id(app) == Some(p.pane) {
        if p.copy {
            if let Some(pane) = crate::tree::find_pane_mut_by_id_global(app, p.pane) {
                pane.copy_state = None;
            }
        }
        if p.clock {
            app.clock_panes.retain(|id| *id != p.pane);
            app.mode = crate::types::Mode::ClockMode;
        }
        return;
    }
    crate::copy_mode::retarget_mode_to_active_pane(app, Some(p.pane));
}

/// The focused pane of `app` takes back a clock mode parked for it (a pane
/// in clock mode that moved in and got the focus), as copy_mode.rs
/// adopt_clock does on a focus change.
fn adopt_parked_clock(app: &mut AppState) {
    let Some(id) = crate::copy_mode::active_pane_id(app) else { return };
    if matches!(app.mode, crate::types::Mode::Passthrough) {
        if let Some(i) = app.clock_panes.iter().position(|p| *p == id) {
            app.clock_panes.swap_remove(i);
            app.mode = crate::types::Mode::ClockMode;
        }
    }
}

/// Move the `pipe_panes` and `clock_panes` entries of the panes `ids` from
/// one session's state to another's.
pub(crate) fn carry_entries(from: &mut AppState, to: &mut AppState, ids: &[usize]) {
    let (moving, staying): (Vec<_>, Vec<_>) = std::mem::take(&mut from.pipe_panes)
        .into_iter()
        .partition(|p| ids.contains(&p.pane_id));
    from.pipe_panes = staying;
    to.pipe_panes.extend(moving);
    for id in ids {
        if let Some(i) = from.clock_panes.iter().position(|c| c == id) {
            from.clock_panes.remove(i);
            if !to.clock_panes.contains(id) {
                to.clock_panes.push(*id);
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_shared_cross_moves.rs"]
mod tests_issue798_shared_cross_moves;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_moved_pane_state.rs"]
mod tests_issue798_moved_pane_state;
