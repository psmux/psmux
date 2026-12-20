//! Request handling of the shared server, one request of one session at a time.
//!
//! The arms below marked "copied" are copies of run_server's arms
//! (server/mod.rs at 86a78100; each copy names its source line) so the shared
//! server does exactly what a per session server does for those requests. The
//! owner ruling forbids changing run_server to share them, and copying is the
//! approach the ruling prefers. The arms written for the shared server are
//! marked "shared". Any request without an arm here is dropped: a one shot
//! command is refused before it gets this far (`router`/`reply`), so what can
//! still arrive unhandled is an attached client's request for a feature step 2
//! does not have, which then does nothing, and its reply channel closes.
//!
//! The locals the copied arms use (`state_dirty`, `meta_dirty`, `hook_event`,
//! `notify_events`, `echo_pending_until`, `temp_focus_restore`, `names_pane`)
//! are run_server's per request locals; they are loaded from and stored back
//! to the session's `SessionLoop` around the request.

#![allow(unused_variables, unused_mut, unused_assignments, clippy::all)]

use super::super::*;
use super::server::{Flow, SessionLoop};

/// Run one request of a session (`dispatch_request`). #798 step 3: the held
/// empty server's formats are expanded as on a server with no session, and
/// only for its own request: the flag is per thread and the loop thread runs
/// every session, so it is cleared after each request (a session made next,
/// its `new-session -P -F` record, saw it still set).
pub(crate) fn dispatch(
    app: &mut AppState,
    lp: &mut SessionLoop,
    req: CtrlReq,
    pty_system: &dyn portable_pty::PtySystem,
) -> io::Result<Flow> {
    let req = if app.is_warm_server() && app.windows.is_empty() { held_formats(req, app) } else { req };
    let out = dispatch_request(app, lp, req, pty_system);
    crate::format::set_sessionless(false);
    out
}

/// The held empty server has no window, and a windowless `AppState` resolves
/// only a few server scope variables (format.rs `expand_var_inner`), so
/// `#{socket_path}`, the identity a client captures from the empty server
/// (#734), is put in before the format is expanded. tmux resolves it on a
/// server with no session.
fn held_formats(req: CtrlReq, app: &AppState) -> CtrlReq {
    let path = crate::socket_path::server_socket_path(app.socket_name.as_deref()).replace('#', "##");
    let fix = |f: String| f.replace("#{socket_path}", &path);
    match req {
        CtrlReq::ExpandFormat(f, r) => CtrlReq::ExpandFormat(fix(f), r),
        CtrlReq::ExpandFormatNoTarget(f, r) => CtrlReq::ExpandFormatNoTarget(fix(f), r),
        CtrlReq::DisplayMessage(resp, f, pane, status, ms, client, flags) if !flags.literal => {
            CtrlReq::DisplayMessage(resp, fix(f), pane, status, ms, client, flags)
        }
        other => other,
    }
}

fn dispatch_request(
    // `mut` so the copied arms' `&mut app` / `&app` (run_server owns its
    // AppState by value) coerce to the session's state unchanged.
    mut app: &mut AppState,
    lp: &mut SessionLoop,
    req: CtrlReq,
    pty_system: &dyn portable_pty::PtySystem,
) -> io::Result<Flow> {
    let _query = crate::platform::process_info::query_scope();
    let mut flow = Flow::Continue;
    let mut state_dirty = lp.state_dirty;
    let mut meta_dirty = lp.meta_dirty;
    let mut echo_pending_until = lp.echo_pending_until;
    let mut temp_focus_restore = lp.temp_focus_restore.take();
    #[allow(clippy::never_loop)]
    // copied from run_server (server/mod.rs at 2014b9e8): a source job's
    // command runs with its file as #{current_file}
    // (source_job::CURRENT_FILE_PREFIX). The file it replaced is put back
    // when this request is done, as run_server does before its next one.
    let mut current_file_restore: Option<String> = None;
    let req = match req {
        CtrlReq::InFile(file, inner) => {
            current_file_restore = Some(crate::config::swap_current_config_file(&file));
            *inner
        }
        other => other,
    };
    for req in std::iter::once(req) {
        temp_target::restore_temp_focus(app, &mut temp_focus_restore);
        let names_pane = matches!(&req, CtrlReq::Targeted(t, _)
            if t.win.is_some() || t.win_name.is_some() || t.pane.is_some());
        let req = match req {
            CtrlReq::Targeted(target, inner) => {
                match temp_target::apply_temp_target(app, &mut temp_focus_restore, &target) {
                    Ok(()) => *inner,
                    Err(msg) => {
                        app.status_message = Some((msg, Instant::now(), None));
                        state_dirty = true;
                        continue;
                    }
                }
            }
            other => other,
        };
        let Some(req) = crate::server::options::divert_shadowed_global_request(app, req) else {
            meta_dirty = true;
            state_dirty = true;
            continue;
        };
        // shared (#798 round 22): break-pane, join-pane, move-pane,
        // move-window and swap-window are served within one session. One
        // whose -s or -t names another session of this server is stage 2 and
        // stays refused exactly as before: the status line names it and its
        // reply channel closes, as the catch all arm below does.
        if let Some(name) = super::moves::cross_session_name(app, &req) {
            app.status_message = Some((super::refused::message(name), Instant::now(), None));
            state_dirty = true;
            // r27: link-window's reply carries the refusal, so a one shot
            // `link-window -s B:0` exits 1 with it instead of 0 with nothing.
            if let CtrlReq::LinkWindowReq { resp, .. } = req {
                let _ = resp.send(Err(super::refused::message(name)));
            }
            continue;
        }
        // #232 follow up, as run_server: a query (list-sessions, show-options,
        // display-message -p, ...) changes nothing a client shows, so it owes
        // no frame; a rebuilt one re-expanded the status clock and went out.
        let mutates_state = !req.is_read_only_query() && !matches!(&req,
            CtrlReq::DumpState(..)
            | CtrlReq::SendText(_)
            | CtrlReq::SendKey(_)
            | CtrlReq::SendPaste(_)
            | CtrlReq::WindowDump(..)
            | CtrlReq::WindowLayout(..)
            | CtrlReq::PtyWake
            | CtrlReq::ClientActivity(_)
        );
        let mut hook_event: Option<&str> = None;
        let mut notify_events: Vec<&str> = Vec::new();
        let _prev_active_idx = app.active_idx;
        let _req_tag: &str = "";
        // #798 step 3: the held empty server (the only `__warm__` session
        // of a shared server) answers as a server with no session, as the
        // default mode's held standby does (run_server, #734).
        crate::format::set_sessionless(app.is_warm_server());
        match req {
                // shared: session and server lifetime
                CtrlReq::KillSession => {
                    if let Some(cmds) = app.hooks.get("session-closed") { let cmds = cmds.clone(); crate::commands::run_hook_commands(app, &cmds); }
                    flow = Flow::EndSession;
                }
                CtrlReq::KillServer => {
                    flow = Flow::KillServer { scoped_all: None };
                }
                CtrlReq::KillServerScoped(all) => {
                    flow = Flow::KillServer { scoped_all: Some(all) };
                }
                CtrlReq::HasSession(resp) => {
                    // This listener belongs to a live session of this server.
                    let _ = resp.send(true);
                }
                CtrlReq::DumpState(resp, allow_nc, dump_client_id) => {
                    lp.state_dirty = state_dirty;
                    lp.meta_dirty = meta_dirty;
                    super::frame::dump_state(app, lp, resp, allow_nc, dump_client_id)?;
                    state_dirty = lp.state_dirty;
                    meta_dirty = lp.meta_dirty;
                    continue;
                }
                CtrlReq::ClientDetach(cid) => {
                    // shared: run_server's arm, but the destroy-unattached end
                    // ends this session, never the process.
                    lp.dump_state_seen_full.remove(&cid);
                    lp.clients.remove(&cid);
                    lp.viewers.remove(&cid);
                    lp.pushed_keys.remove(&cid);
                    if app.reap_client(cid) {
                        if crate::resize_window::refresh_dynamic_window_sizes(app) {
                            resize_all_panes(app);
                        }
                        hook_event = Some("client-detached");
                        if app.attached_clients == 0 && app.destroy_unattached {
                            flow = Flow::EndSession;
                        }
                    }
                }
                // copied from server/mod.rs run_server (the ForceDetachClient,
                // ForceDetachClientByTty, DetachAllOtherClients and
                // DetachAllClients arms at 572031af), #798 round 26. Each acts
                // on THIS session's clients; `-a` reaching the other sessions
                // of the server is the loop's (`server::detach_across`). The
                // shared changes: a detached client also leaves the session's
                // frame receivers (`lp.clients`), and destroy-unattached ends
                // this session, never the process (as ClientDetach above).
                CtrlReq::ForceDetachClient(target_cid) => {
                    detach_these(app, lp, &[target_cid], "DETACH", &mut hook_event);
                    if app.attached_clients == 0 && app.destroy_unattached {
                        flow = Flow::EndSession;
                    }
                }
                CtrlReq::ForceDetachClientByTty(tty, kill_parent) => {
                    if let Some(cid) = resolve_detach_target(app, &tty) {
                        let directive = if kill_parent { "DETACH-KILL-PARENT" } else { "DETACH" };
                        let was_present = app.client_registry.contains_key(&cid);
                        detach_these(app, lp, &[cid], directive, &mut hook_event);
                        if was_present && app.attached_clients == 0 && app.destroy_unattached {
                            flow = Flow::EndSession;
                        }
                    }
                }
                CtrlReq::DetachAllOtherClients(except_cid, except_tty, kill_parent) => {
                    let targets: Vec<u64> = detach_others_targets(app, except_cid, except_tty.as_deref())
                        .into_iter()
                        .map(|(cid, _)| cid)
                        .collect();
                    let directive = if kill_parent { "DETACH-KILL-PARENT" } else { "DETACH" };
                    detach_these(app, lp, &targets, directive, &mut hook_event);
                    if app.attached_clients == 0 && app.destroy_unattached {
                        flow = Flow::EndSession;
                    }
                }
                CtrlReq::DetachAllClients(kill_parent) => {
                    let targets: Vec<u64> = app.client_registry.keys().copied().collect();
                    let directive = if kill_parent { "DETACH-KILL-PARENT" } else { "DETACH" };
                    detach_these(app, lp, &targets, directive, &mut hook_event);
                    if !targets.is_empty() {
                        app.latest_client_id = None;
                        app.client_prefix_active = false;
                        app.current_key_table = None;
                    }
                    if app.attached_clients == 0 && app.destroy_unattached {
                        flow = Flow::EndSession;
                    }
                }
                // copied from server/mod.rs run_server (line 3223 at 86a78100)
                CtrlReq::NewWindow(cmd, name, detached, start_dir, title, empty, env_sets, placement, outcome) => {
                    if let Some(cmds) = app.hooks.get("before-new-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // Expand format variables like #{pane_current_path} (#111)
                    let start_dir = start_dir.map(|d| expand_format(&d, &app)).filter(|d| !d.is_empty());
                    // Issue #630: do NOT chdir the server process into the start
                    // directory. CreatePseudoConsole() spawns the pane's conhost.exe
                    // from THIS process, so the host inherits the server's Win32
                    // current directory and then holds an open handle on it for the
                    // pane's entire life. That blocks deletion of the directory with
                    // Win32 error 32 ("used by another process") long after the pane's
                    // shell has cd'd away, and no `cd` can ever move the host.
                    //
                    // The start directory reaches the pane's SHELL explicitly instead,
                    // which is the only process that should hold it: a cold spawn gets
                    // it as lpCurrentDirectory through CommandBuilder::cwd() (see
                    // pane.rs, usable_start_dir), and a warm transplant gets it through
                    // pane::silent_rehome(). A shell releases the directory as soon as
                    // it cd's elsewhere, which is the tmux behaviour.
                    let result = run_new_window(
                        &mut app, &*pty_system, cmd.as_deref(), name.as_deref(), detached,
                        start_dir.as_deref(), title, empty, &env_sets, &placement, &mut notify_events);
                    crate::resize_window::refresh_dynamic_window_sizes(&mut app);
                    match result {
                        Ok(created) => {
                            // Replenish warm pane pool for next new-window
                            // Warm-pane replenish is deferred OFF the command path: it
                            // runs at the loop top during an idle gap (Tier 3), so a burst
                            // of window-creates never chains blocking spawns that stall
                            // other clients' commands.
                            resize_all_panes(&mut app); meta_dirty = true; state_dirty = true;
                            if created.is_some() { notify_events.push("window-linked"); hook_event = Some("after-new-window"); }
                            if let Some(tx) = outcome { let _ = tx.send(Ok(())); }
                        }
                        Err(msg) => {
                            // An attached client (command prompt, key binding) has
                            // no reply stream: show it like move-window does.
                            app.status_message = Some((msg.clone(), Instant::now(), None));
                            resize_all_panes(&mut app); meta_dirty = true; state_dirty = true;
                            if let Some(tx) = outcome { let _ = tx.send(Err(msg)); }
                        }
                    }
                }
                // copied from server/mod.rs run_server (line 3265 at 86a78100)
                CtrlReq::NewWindowPrint(cmd, name, detached, start_dir, format_str, resp, title, empty, env_sets, placement) => {
                    if let Some(cmds) = app.hooks.get("before-new-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    let start_dir = start_dir.map(|d| expand_format(&d, &app)).filter(|d| !d.is_empty());
                    // No server chdir here: the pane's start directory is handed to the
                    // shell alone, never to the ConPTY host. See the #630 note on
                    // CtrlReq::NewWindow above.
                    let result = run_new_window(
                        &mut app, &*pty_system, cmd.as_deref(), name.as_deref(), detached,
                        start_dir.as_deref(), title, empty, &env_sets, &placement, &mut notify_events);
                    crate::resize_window::refresh_dynamic_window_sizes(&mut app);
                    match result {
                        Ok(created) => {
                            // Use full format engine for -P output (tmux compatible).
                            // `-S` selecting an existing window prints nothing (tmux
                            // returns before the print).
                            let pane_info = match created {
                                Some(pos) => {
                                    let fmt = format_str.as_deref().unwrap_or("#{session_name}:#{window_index}");
                                    crate::format::expand_format_for_window(fmt, &app, pos)
                                }
                                None => String::new(),
                            };
                            let _ = resp.send(pane_info);
                            resize_all_panes(&mut app); meta_dirty = true; state_dirty = true;
                            if created.is_some() { notify_events.push("window-linked"); hook_event = Some("after-new-window"); }
                        }
                        Err(msg) => {
                            app.status_message = Some((msg.clone(), Instant::now(), None));
                            resize_all_panes(&mut app); meta_dirty = true; state_dirty = true;
                            let _ = resp.send(format!("ERROR: {}", msg));
                        }
                    }
                }
                // copied from server/mod.rs run_server (line 3298 at 86a78100)
                CtrlReq::SplitWindow(k, cmd, detached, start_dir, split_size, resp, title, env_sets, zoom_after_split) => {
                    if let Some(cmds) = app.hooks.get("before-split-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // tmux: split-window without -Z permanently unzooms (#82)
                    unzoom_if_zoomed(&mut app);
                    // tmux: split-window INSIDE a floating pane creates ANOTHER
                    // floating pane (offset from it), not a tiled split.
                    let float_src = {
                        let win = &app.windows[app.active_idx];
                        win.floating_focus.and_then(|fi| win.floating.get(fi)).map(|fp| (fp.x, fp.y, fp.w, fp.h, fp.border.clone()))
                    };
                    if let Some((sx, sy, sw, sh, sborder)) = float_src {
                        // Floating panes are overlays, so tiled-window zoom does
                        // not apply to splits created from a floating pane.
                        let win_w = app.last_window_area.width.max(10);
                        let win_h = app.last_window_area.height.max(10);
                        let nx = (sx + 2).min(win_w.saturating_sub(sw));
                        let ny = (sy + 2).min(win_h.saturating_sub(sh));
                        let inner_h = sh.saturating_sub(2).max(1);
                        let inner_w = sw.saturating_sub(2).max(1);
                        let cmdstr = cmd.clone().unwrap_or_default();
                        let sd = start_dir.clone().map(|d| expand_format(&d, &app)).filter(|d| !d.is_empty());
                        let pane_id = app.next_pane_id;
                        if let Some(mut pane) = crate::popup::create_popup_pane(&cmdstr, sd.as_deref(), inner_h, inner_w, pane_id, &app.session_name, &app.environment, &app.env_scopes.child_removals(&app.environment), app.host_colors.as_ref(), &expand_format(&app.default_shell, &app)) {
                            app.next_pane_id += 1;
                            let t = title.clone().unwrap_or_default();
                            if !t.is_empty() { pane.title = t.clone(); pane.title_locked = true; }
                            let win = &mut app.windows[app.active_idx];
                            win.floating.push(crate::types::FloatingPane { pane, x: nx, y: ny, w: sw, h: sh, border: sborder, id: pane_id, title: t, position: None, styles: Default::default() });
                            if !detached { win.floating_focus = Some(win.floating.len() - 1); }
                            state_dirty = true;
                        }
                        let _ = resp.send(String::new());
                    } else {
                    let start_dir = start_dir.map(|d| expand_format(&d, &app)).filter(|d| !d.is_empty());
                    // No server chdir here: the pane's start directory is handed to the
                    // shell alone, never to the ConPTY host. See the #630 note on
                    // CtrlReq::NewWindow above.
                    let prev_pane_id = crate::tree::get_active_pane_id(&app.windows[app.active_idx].root, &app.windows[app.active_idx].active_path);
                    let keep = split_size.keep.clone();
                    let split_succeeded = match crate::pane::split_active_placed(&mut app, k, cmd.as_deref(), Some(&*pty_system), start_dir.as_deref(), &env_sets, split_size) {
                        Err(e) => {
                            let msg = format!("split-window: {e}");
                            app.status_message = Some((msg.clone(), std::time::Instant::now(), None));
                            let _ = resp.send(format!("psmux: {msg}"));
                            false
                        }
                        Ok(()) => {
                            let _ = resp.send(String::new());
                            true
                        }
                    };
                    // `-l` is applied by the split itself, in cells (tmux
                    // layout_split_sizes); it used to be rewritten here as a
                    // percentage of the WINDOW after a 50/50 split.
                    // -k / -m: the new pane stays until a key is typed in it.
                    if split_succeeded {
                        crate::pane::apply_split_keep(&mut app, &keep);
                    }
                    // -T: the just-created pane is currently active in this
                    // window, so set its title before any detached revert.
                    if let Some(t) = title.filter(|_| split_succeeded) {
                        let win = &mut app.windows[app.active_idx];
                        if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                            p.title_locked = !t.is_empty();
                            p.title = t;
                        }
                    }
                    if detached {
                        // Capture new pane ID before reverting focus
                        let new_pane_id = crate::tree::get_active_pane_id(
                            &app.windows[app.active_idx].root,
                            &app.windows[app.active_idx].active_path,
                        );
                        // Revert focus to the previously active pane, found
                        // by id: with -b it is no longer child 0, and a split
                        // into a same-kind parent did not nest it at all.
                        let win = &mut app.windows[app.active_idx];
                        if let Some(p) = prev_pane_id.and_then(|id| crate::tree::find_path_by_id(&win.root, id)) {
                            win.active_path = p;
                        }
                        // Detached splits never focus the new pane: remove
                        // from MRU entirely so directional nav tie-breaks by
                        // pane_index among equally-unvisited candidates (#70).
                        if let Some(nid) = new_pane_id {
                            let win = &mut app.windows[app.active_idx];
                            win.pane_mru.retain(|&id| id != nid);
                        }
                    } else {
                        // Non-detached: new pane keeps focus.
                        // Cancel temp_focus_restore so -t doesn't revert (#112).
                        // The temporary focus just became permanent.
                        temp_focus_restore = None;
                        app.temp_focus_saved_active = None;
                    }
                    if zoom_after_split && split_succeeded {
                        // Give every pane its new cell BEFORE zooming: a zoom
                        // skips the hidden panes, so the pane just split stayed
                        // at its old height (tmux layout_fix_panes runs first).
                        resize_all_panes(&mut app);
                        toggle_zoom(&mut app);
                    }
                    // Replenish warm pane for the next new-window/split
                    // Warm-pane replenish is deferred OFF the command path: it
                    // runs at the loop top during an idle gap (Tier 3), so a burst
                    // of window-creates never chains blocking spawns that stall
                    // other clients' commands.
                    resize_all_panes(&mut app); meta_dirty = true;
                    if split_succeeded { hook_event = Some("after-split-window"); }
                    }
                }
                // copied from server/mod.rs run_server (line 3402 at 86a78100)
                CtrlReq::SplitWindowPrint(k, cmd, detached, start_dir, split_size, format_str, resp, title, env_sets, zoom_after_split) => {
                    if let Some(cmds) = app.hooks.get("before-split-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    unzoom_if_zoomed(&mut app);
                    let start_dir = start_dir.map(|d| expand_format(&d, &app)).filter(|d| !d.is_empty());
                    // No server chdir here: the pane's start directory is handed to the
                    // shell alone, never to the ConPTY host. See the #630 note on
                    // CtrlReq::NewWindow above.
                    let prev_pane_id = crate::tree::get_active_pane_id(&app.windows[app.active_idx].root, &app.windows[app.active_idx].active_path);
                    let keep = split_size.keep.clone();
                    let mut refused: Option<String> = None;
                    let split_succeeded = match crate::pane::split_active_placed(&mut app, k, cmd.as_deref(), Some(&*pty_system), start_dir.as_deref(), &env_sets, split_size) {
                        Err(e) => {
                            let msg = format!("split-window: {e}");
                            app.status_message = Some((msg.clone(), std::time::Instant::now(), None));
                            refused = Some(format!("psmux: {msg}"));
                            false
                        }
                        Ok(()) => true,
                    };
                    // -k / -m: the new pane stays until a key is typed in it.
                    if split_succeeded {
                        crate::pane::apply_split_keep(&mut app, &keep);
                    }
                    // -T: set the new (currently active) pane's title.
                    if let Some(t) = title.filter(|_| split_succeeded) {
                        let win = &mut app.windows[app.active_idx];
                        if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                            p.title_locked = !t.is_empty();
                            p.title = t;
                        }
                    }
                    // Use full format engine for -P output (tmux compatible)
                    let fmt = format_str.as_deref().unwrap_or("#{session_name}:#{window_index}.#{pane_index}");
                    let pane_info = crate::format::expand_format_for_window(fmt, &app, app.active_idx);
                    if detached {
                        // Capture new pane ID before reverting focus
                        let new_pane_id = crate::tree::get_active_pane_id(
                            &app.windows[app.active_idx].root,
                            &app.windows[app.active_idx].active_path,
                        );
                        let win = &mut app.windows[app.active_idx];
                        if let Some(p) = prev_pane_id.and_then(|id| crate::tree::find_path_by_id(&win.root, id)) {
                            win.active_path = p;
                        }
                        // Detached splits: remove from MRU (#70 pane_index tie-break)
                        if let Some(nid) = new_pane_id {
                            let win = &mut app.windows[app.active_idx];
                            win.pane_mru.retain(|&id| id != nid);
                        }
                    } else {
                        temp_focus_restore = None;
                        app.temp_focus_saved_active = None;
                    }
                    if zoom_after_split && split_succeeded {
                        // Give every pane its new cell BEFORE zooming: a zoom
                        // skips the hidden panes, so the pane just split stayed
                        // at its old height (tmux layout_fix_panes runs first).
                        resize_all_panes(&mut app);
                        toggle_zoom(&mut app);
                    }
                    let _ = resp.send(refused.unwrap_or(pane_info));
                    // Replenish warm pane
                    // Warm-pane replenish is deferred OFF the command path: it
                    // runs at the loop top during an idle gap (Tier 3), so a burst
                    // of window-creates never chains blocking spawns that stall
                    // other clients' commands.
                    resize_all_panes(&mut app); meta_dirty = true;
                    if split_succeeded { hook_event = Some("after-split-window"); }
                }
                // copied from server/mod.rs run_server (line 3463 at 86a78100)
                CtrlReq::KillPane => {
                    if let Some(cmds) = app.hooks.get("before-kill-pane") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // A focused floating pane is closed by kill-pane instead of a
                    // tiled pane. The child is dropped with the FloatingPane.
                    let closed_float = {
                        let win = &mut app.windows[app.active_idx];
                        if let Some(fi) = win.floating_focus {
                            if fi < win.floating.len() {
                                let mut fp = win.floating.remove(fi);
                                let _ = fp.pane.child.kill();
                                win.floating_focus = if win.floating.is_empty() { None } else { Some(win.floating.len() - 1) };
                                true
                            } else { false }
                        } else { false }
                    };
                    if closed_float {
                        state_dirty = true;
                    } else {
                        let win = &app.windows[app.active_idx];
                        let win_id = win.id;
                        let killed_active = crate::tree::get_active_pane_id(&win.root, &win.active_path)
                            .map_or(false, |pid| temp_target::is_real_active_pane(&app, &temp_focus_restore, app.active_idx, pid));
                        unzoom_if_zoomed(&mut app); let _ = kill_active_pane(&mut app); resize_all_panes(&mut app); meta_dirty = true; hook_event = Some("after-kill-pane");
                        control::emit_pane_closed(&app, win_id, killed_active);
                    }
                }
                // copied from server/mod.rs run_server (line 3489 at 86a78100)
                CtrlReq::KillPaneById(pid) => {
                    if let Some(cmds) = app.hooks.get("before-kill-pane") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // A floating %id closes that float, as `kill-pane` does
                    // for the focused one. kill_pane_by_id walks the tiled
                    // tree only, so `kill-pane -t <float>` used to do nothing
                    // at exit 0 (issue #793 follow up).
                    if let Some((wi, fi)) = crate::tree::find_floating_by_id(&app, pid) {
                        let win = &mut app.windows[wi];
                        let focused_id = win.floating_focus.and_then(|f| win.floating.get(f)).map(|fp| fp.id);
                        let mut fp = win.floating.remove(fi);
                        let _ = fp.pane.child.kill();
                        win.floating_focus = match focused_id {
                            Some(id) if id != pid => win.floating.iter().position(|f| f.id == id),
                            Some(_) if !win.floating.is_empty() => Some(win.floating.len() - 1),
                            _ => None,
                        };
                        state_dirty = true;
                    } else {
                        let win = app.windows.iter()
                            .position(|w| crate::tree::find_path_by_id(&w.root, pid).is_some())
                            .map(|wi| (app.windows[wi].id, temp_target::is_real_active_pane(&app, &temp_focus_restore, wi, pid)));
                        unzoom_if_zoomed(&mut app); let _ = kill_pane_by_id(&mut app, pid); resize_all_panes(&mut app); meta_dirty = true; hook_event = Some("after-kill-pane");
                        if let Some((win_id, killed_active)) = win { control::emit_pane_closed(&app, win_id, killed_active); }
                    }
                }
                // copied from server/mod.rs run_server (line 3812, #964)
                CtrlReq::KillPanesExcept { pane, filter } => {
                    if let Some(cmds) = app.hooks.get("before-kill-pane") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // tmux cmd_kill_pane_all (#964), as in run_server.
                    let target = match pane {
                        Some(pid) => crate::tree::find_floating_by_id(&app, pid).map(|(wi, _)| (wi, pid))
                            .or_else(|| app.windows.iter().position(|w| crate::tree::find_path_by_id(&w.root, pid).is_some()).map(|wi| (wi, pid))),
                        None => {
                            let win = &app.windows[app.active_idx];
                            win.floating_focus.and_then(|f| win.floating.get(f)).map(|fp| fp.id)
                                .or_else(|| crate::tree::get_active_pane_id(&win.root, &win.active_path))
                                .map(|pid| (app.active_idx, pid))
                        }
                    };
                    if let Some((wi, keep)) = target {
                        let win_id = app.windows[wi].id;
                        let keep_tiled = crate::tree::find_path_by_id(&app.windows[wi].root, keep).is_some();
                        // -f spares the panes it expands false for (cmd_kill_pane_filter).
                        let spare = crate::pane::kill_pane_filter_spares(&app, wi, keep, filter.as_deref());
                        let real_active = |id: usize| temp_target::is_real_active_pane(&app, &temp_focus_restore, wi, id);
                        let killed_active = keep_tiled && !real_active(keep) && !spare.iter().any(|&id| real_active(id));
                        // An unzoom alone changes the window flags too.
                        let unzoomed = app.windows[wi].zoom_saved.is_some();
                        let killed = crate::pane::kill_panes_except_sparing(&mut app, wi, keep, &spare);
                        if killed > 0 || unzoomed {
                            resize_all_panes(&mut app); meta_dirty = true; state_dirty = true;
                            control::emit_panes_closed(&app, win_id, killed_active, killed + unzoomed as usize);
                        }
                    }
                    hook_event = Some("after-kill-pane");
                }
                // copied from server/mod.rs run_server (line 3514 at 86a78100)
                CtrlReq::CapturePane(resp, pane_id, preserve_trailing) => {
                    // Note: do NOT gate on is_active_pane_squelched here.
                    // Returning empty during the cd+cls squelch window makes
                    // iTerm2's initial attach paint a blank screen, since
                    // capture-pane is only requested once on attach.  Return
                    // current parser screen content; it's just cell text and
                    // any stale frame is harmless (subsequent %output rewrites).
                    if let Some(text) = capture_active_pane_text(&mut app, pane_id, preserve_trailing)? { let _ = resp.send(text); } else { let _ = resp.send(String::new()); }
                }
                // copied from server/mod.rs run_server (line 3523 at 86a78100)
                CtrlReq::CapturePaneStyled(resp, s, e, pane_id, preserve_trailing) => {
                    if let Some(text) = capture_active_pane_styled(&mut app, s, e, pane_id, preserve_trailing)? { let _ = resp.send(text); } else { let _ = resp.send(String::new()); }
                }
                // copied from server/mod.rs run_server (line 3526 at 86a78100)
                CtrlReq::CapturePaneRange(resp, s, e, pane_id, preserve_trailing) => {
                    if let Some(text) = capture_active_pane_range(&mut app, s, e, pane_id, preserve_trailing)? { let _ = resp.send(text); } else { let _ = resp.send(String::new()); }
                }
                // copied from server/mod.rs run_server (line 3529 at 86a78100)
                CtrlReq::CapturePaneSaved { resp, start, end, pane_id, styled, opts } => {
                    // A read that fails answers empty: a ? here would end the server.
                    let text = if styled {
                        crate::copy_mode::capture_pane_styled_from(&mut app, start, end, pane_id, opts, true).unwrap_or(None)
                    } else if start.is_some() || end.is_some() {
                        crate::copy_mode::capture_pane_range_from(&mut app, start, end, pane_id, opts, true).unwrap_or(None)
                    } else {
                        crate::copy_mode::capture_pane_text_from(&mut app, pane_id, opts, true).unwrap_or(None)
                    };
                    let _ = resp.send(text);
                }
                // copied from server/mod.rs run_server (line 3676 at 86a78100)
                CtrlReq::ResolveTarget { kind, spec, resp } => {
                    let result = crate::commands::resolve_in_server_target(&app, kind, &spec);
                    if let Err(ref msg) = result {
                        // The status bar, as for ValidateTarget below.
                        app.status_message = Some((helpers::status_line_error(msg), Instant::now(), None));
                        state_dirty = true;
                    }
                    let _ = resp.send(result);
                }
                // copied from server/mod.rs run_server (line 3685 at 86a78100)
                CtrlReq::ValidateTarget { target, resp } => {
                    match temp_target::resolve_temp_target(&app, &target) {
                        Ok(resolved) => { let _ = resp.send(Ok(resolved)); }
                        Err(msg) => {
                            // Surface in the status bar for attached clients,
                            // same convention as join-pane (#437) and
                            // kill-window (8edd1cb). The Err reply makes the
                            // connection thread skip the command.
                            app.status_message = Some((helpers::status_line_error(&msg), Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                    }
                }
                // Unwrapped at the top of this loop; TargetedSender never
                // nests one inside another.
                // copied from server/mod.rs run_server (line 3702 at 86a78100)
                CtrlReq::SessionInfo(resp) => {
                    let num_attached = app.client_registry.len();
                    let attached = if num_attached > 0 { " (attached)" } else { "" };
                    let group = if let Some(ref g) = app.session_group {
                        format!(" (group {})", g)
                    } else {
                        String::new()
                    };
                    let windows = app.windows.len();
                    let created = crate::strftime::format("%a %b %e %H:%M:%S %Y", &app.created_at).unwrap_or_default();
                    let line = format!("{}: {} windows (created {}){}{}\n", app.session_name, windows, created, group, attached);
                    let _ = resp.send(line);
                }
                // copied from server/mod.rs run_server (line 3715 at 86a78100)
                CtrlReq::SessionInfoFormat(resp, fmt) => {
                    // shared: a grouped session's group formats (groups.rs).
                    let fmt = super::groups::group_fmt(&fmt);
                    let line = crate::format::format_list_sessions(&app, &fmt);
                    let _ = resp.send(format!("{}\n", line));
                }
                // copied from server/mod.rs run_server (line 3719 at 86a78100)
                CtrlReq::ExpandFormat(fmt, resp) => {
                    // Synchronous by design: the caller is a connection thread
                    // that is about to run the expanded string, and it has
                    // already decided the round trip is worth it (it only sends
                    // this when the command actually contains a `#`).
                    // Untimed, like tmux's format_expand: every sender is a
                    // shell command or a set-option -F value, where `%` is
                    // not strftime (issue #734 follow up).
                    let fmt = super::groups::group_fmt(&fmt); // shared: groups.rs
                    let _ = resp.send(crate::format::expand_format_untimed(&fmt, &app));
                }
                // copied from server/mod.rs run_server (line 3729 at 86a78100)
                CtrlReq::ExpandFormatNoTarget(fmt, resp) => {
                    let fmt = super::groups::group_fmt(&fmt); // shared: groups.rs
                    // Untimed, as tmux's format_single_from_target is.
                    let text = crate::format::with_sessionless(true, || crate::format::expand_format_untimed(&fmt, &app));
                    let _ = resp.send(text);
                }
                // copied from server/mod.rs run_server (line 3734 at 86a78100)
                CtrlReq::ClientAttach(cid, pid, features) => {
                    lp.clients.insert(cid); // shared: frames go to this session's clients only
                    lp.pushed_keys.clear(); // a full repaint: every receiver is owed the frame
                    // Registration and the attached counter are one idempotent
                    // operation. A duplicate attach for the same connection
                    // must not leave the session permanently ghost-attached.
                    if app.register_client_with_pid(cid, false, pid) {
                        if let Some(features) = features {
                            app.client_registry.get_mut(&cid).unwrap().termfeatures = features;
                        }
                        // A client that attaches here has just changed the
                        // session it is looking at, which is exactly when tmux
                        // fires it: server-client.c:448
                        // `server_client_set_session` calls
                        // `server_client_fire_session_changed(c, old)` at :472
                        // for every set, attach and switch-client alike, and
                        // that fires client-session-changed at :415. psmux runs
                        // one server per session, so the session a client
                        // switches TO is this server and the attach is the
                        // switch (issue #691).
                        notify_events.push("client-session-changed");
                        hook_event = Some("client-attached");
                        // Sixel resync (#431): the attaching client has an
                        // empty blob cache, so ship every visible blob again.
                        app.shipped_image_ids.clear();
                        state_dirty = true;
                        // update-environment from the ATTACHING client's
                        // environment (tmux cmd-attach-session.c environ_update
                        // from c->environ, #775), sent as `client-environ` just
                        // before the attach. This used to read the server's own
                        // environment, so it never changed anything, and it
                        // dropped a missing name instead of recording -NAME.
                        if let Some(src) = app.env_scopes.pending_client_environ.take() {
                            app.client_registry.get_mut(&cid).unwrap().term = crate::terminal_overrides::environ_term(&src);
                            let patterns = app.update_environment.values();
                            crate::environ::update_environment(&mut app.environment, &mut app.env_scopes, &patterns, &src, false);
                        }
                    }
                }
                // copied from server/mod.rs run_server (line 3800 at 86a78100)
                CtrlReq::DumpLayout(resp) => {
                    let json = dump_layout_json(&mut app)?;
                    let _ = resp.send(json);
                }
                // copied from server/mod.rs run_server (line 4146 at 86a78100)
                CtrlReq::SendText(s) => {
                    // A copy-mode prompt is drawn by the client from the
                    // status message, so a key that only edits that prompt
                    // changes no pane cell: the frame diff is empty and
                    // nothing would be pushed until the client's once a
                    // second dump-state poll. Moving the cursor inside the
                    // prompt is exactly that case, so the push is owed
                    // whenever a prompt was open before the key or is open
                    // after it, which also covers the one that opens or
                    // closes it.
                    let prompt_before = crate::copy_mode::copy_prompt_text(&app.mode).is_some();
                    crate::server::helpers::clear_status_message_on_key(&mut app);
                    crate::input::stamp_interactive_text(&mut app);
                    // Typing into a direct-scrolled pane shows its live screen
                    // again, before the key can be taken by a mode it opens.
                    if crate::input::snap_interactive_to_live(&mut app) {
                        state_dirty = true;
                    }
                    // remain-on-exit key: a typed key closes a dead pane and goes
                    // nowhere else (server-client.c:1411-1428).
                    if crate::server::helpers::close_dead_key_pane(&mut app) {
                        state_dirty = true;
                    } else {
                        send_text_to_active(&mut app, &s)?;
                    }
                    if prompt_before || crate::copy_mode::copy_prompt_text(&app.mode).is_some() {
                        state_dirty = true;
                    }
                    echo_pending_until = Some(Instant::now());
                }
                // copied from server/mod.rs run_server (line 4170 at 86a78100)
                CtrlReq::ClientActivity(cid) => {
                    // `#{client_activity}` is the last input from THIS client
                    // (tmux c->activity_time), not its last resize (#724).
                    if let Some(info) = app.client_registry.get_mut(&cid) {
                        info.last_activity = Instant::now();
                    }
                    // Typing, clicking, scrolling: this client is the one in
                    // use, so `window-size latest` must size the window for
                    // it.  The resize only runs when the geometry changes.
                    if crate::resize_window::note_client_activity(&mut app, cid) {
                        resize_all_panes(&mut app);
                        state_dirty = true;
                        meta_dirty = true;
                    }
                }
                // copied from server/mod.rs run_server (line 4185 at 86a78100)
                CtrlReq::PtyWake => { /* the wake itself is the whole point; the
                    PTY_DATA_READY swap above already set state_dirty. */ }
                // copied from server/mod.rs run_server (line 4187 at 86a78100)
                CtrlReq::SendKey(k) => {
                    // Same as SendText above: a prompt edit owes a frame even
                    // though no cell changed.
                    let prompt_before = crate::copy_mode::copy_prompt_text(&app.mode).is_some();
                    crate::pty_trace::mark("g", 0, k.as_bytes());
                    crate::server::helpers::clear_status_message_on_key(&mut app);
                    crate::input::stamp_interactive_key(&mut app, &k);
                    if crate::input::snap_interactive_to_live(&mut app) {
                        state_dirty = true;
                    }
                    // remain-on-exit key: a typed key closes a dead pane and goes
                    // nowhere else (server-client.c:1411-1428).
                    if crate::server::helpers::close_dead_key_pane(&mut app) {
                        state_dirty = true;
                    } else {
                        send_key_to_active(&mut app, &k)?;
                    }
                    if prompt_before || crate::copy_mode::copy_prompt_text(&app.mode).is_some() {
                        state_dirty = true;
                    }
                    echo_pending_until = Some(Instant::now());
                }
                // copied from server/mod.rs run_server (line 4203 at 86a78100)
                CtrlReq::SendPaste(s) => {
                    if crate::input::snap_interactive_to_live(&mut app) {
                        state_dirty = true;
                    }
                    send_paste_to_active(&mut app, &s)?;
                    echo_pending_until = Some(Instant::now());
                }
                // copied from server/mod.rs run_server (line 4223 at 86a78100)
                CtrlReq::ZoomPane => {
                    toggle_zoom(&mut app);
                    // tmux window_zoom makes the zoomed pane its window's
                    // active pane (window_set_active_pane), so a `-t` zoom of
                    // another pane keeps that pane active once the request's
                    // temporary focus is put back; otherwise the window showed
                    // the zoomed pane while another one was active (#824).
                    let win = &mut app.windows[app.active_idx];
                    if win.zoom_saved.is_some() {
                        if let Some(pid) = get_active_pane_id(&win.root, &win.active_path) {
                            crate::tree::touch_mru(&mut win.pane_mru, pid);
                            if let Some(saved) = temp_focus_restore.as_mut() {
                                if saved.active_idx == app.active_idx {
                                    saved.pane_id = pid;
                                }
                            }
                        }
                    }
                    state_dirty = true; meta_dirty = true; hook_event = Some("after-resize-pane");
                }
                // tmux: the prefix forces a switch to the prefix table, which
                // drops any `switch-client -T` latch (issue #640).
                // copied from server/mod.rs run_server (line 4245 at 86a78100)
                CtrlReq::PrefixBegin => { app.client_prefix_active = true; app.current_key_table = None; state_dirty = true; }
                // copied from server/mod.rs run_server (line 4246 at 86a78100)
                CtrlReq::PrefixEnd => { app.client_prefix_active = false; state_dirty = true; }
                // copied from server/mod.rs run_server (line 4275 at 86a78100)
                CtrlReq::ClientSize(cid, w, h) => { 
                    lp.pushed_keys.clear(); // a resize repaints from scratch
                    app.client_sizes.insert(cid, (w, h));
                    app.latest_client_id = Some(cid);
                    app.latest_size_client_id = Some(cid);
                    app.client_area = Rect::new(0, 0, w, h);
                    // Update registry with new size and activity timestamp
                    if let Some(info) = app.client_registry.get_mut(&cid) {
                        info.width = w;
                        info.height = h;
                        info.last_activity = std::time::Instant::now();
                    }
                    crate::resize_window::refresh_dynamic_window_sizes(&mut app);
                    resize_all_panes(&mut app);
                    // Reconcile warm pane dimensions through the central
                    // policy module so resize uses the same code path as
                    // every other warm-pane invalidation (#271).
                    let sync = crate::warm_pane_sync::for_resize(
                        &app,
                        app.client_area.height,
                        app.client_area.width,
                    );
                    crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                    hook_event = Some("client-resized");
                }
                // copied from server/mod.rs run_server (line 4299 at 86a78100)
                CtrlReq::HostColors(spec) => {
                    // Issue #473: a client reported its host terminal's colors.
                    // Keep the most recent report: the newest attached client
                    // is what the user is actually looking at.
                    let hc = crate::types::HostColors::from_spec(&spec);
                    if hc.has_any() || hc.dark.is_some() {
                        let changed = app.host_colors.as_ref() != Some(&hc);
                        app.host_colors = Some(hc);
                        // Issue #556: pane reader threads answer color queries
                        // synchronously; publish the update where they can see it.
                        crate::types::set_shared_host_colors(app.host_colors.clone());
                        // The palette is also planted on every pane child as
                        // PSMUX_HOST_COLORS at spawn time, so the spares already
                        // sitting in the warm pool are now holding the wrong one
                        // (usually none at all: this report is how the server
                        // learns its colours in the first place). A child's
                        // environment cannot be rewritten from outside, so the
                        // only honest answer is to retire them.
                        if changed {
                            let sync = crate::warm_pane_sync::for_host_colors_change(&app);
                            crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                            // Remember it for the next server in this data root,
                            // so its spares are born with this palette and this
                            // retirement does not happen again. See
                            // `paths::host_colors_file`.
                            if let Some(ref hc) = app.host_colors {
                                let _ = std::fs::write(
                                    crate::paths::host_colors_file(),
                                    hc.to_spec(),
                                );
                            }
                        }
                    }
                }
                // copied from server/mod.rs run_server (line 4394 at 86a78100)
                CtrlReq::ListWindows(resp) => { helpers::propagate_osc_titles(&mut app); let json = list_windows_json(&app)?; let _ = resp.send(json); }
                // copied from server/mod.rs run_server (line 4395 at 86a78100)
                CtrlReq::ListWindowsTmux(resp) => { helpers::propagate_osc_titles(&mut app); let text = list_windows_tmux(&app); let _ = resp.send(text); }
                // copied from server/mod.rs run_server (line 4396 at 86a78100)
                CtrlReq::ListWindowsFormat(resp, fmt) => { helpers::propagate_osc_titles(&mut app); let text = format_list_windows(&app, &fmt); let _ = resp.send(text); }
                // copied from server/mod.rs run_server (line 4397 at 86a78100)
                CtrlReq::ListTree(fmt, resp) => {
                    let json = match fmt.as_deref() {
                        Some(fmt) => crate::util::list_tree_rows_json(&app, fmt)?,
                        None => list_tree_json(&app)?,
                    };
                    let _ = resp.send(json);
                }
                // copied from server/mod.rs run_server (line 4498 at 86a78100)
                CtrlReq::SendKeys(keys, literal) => {
                    // #828: tmux's send-keys hands its keys to the target
                    // pane (`window_pane_key`, window.c), and a popup, menu
                    // or confirm prompt belongs to a client, which only that
                    // client's own keystrokes reach (server_client_handle_key).
                    // So a send-keys aimed at a window or pane goes past the
                    // overlay to the pane, and the overlay stays open.  An
                    // untargeted or session-only send-keys still drives the
                    // overlay, as psmux scripts have long relied on (closing
                    // a popup with `send-keys Escape`).
                    let overlay = if names_pane && matches!(app.mode,
                        Mode::PopupMode { .. } | Mode::MenuMode { .. } | Mode::ConfirmMode { .. })
                    {
                        Some(std::mem::replace(&mut app.mode, Mode::Passthrough))
                    } else {
                        None
                    };
                    let in_copy = app.mode.in_copy();
                    if in_copy {
                        // In copy/search mode: route through mode-aware handlers
                        if literal {
                            send_text_to_active(&mut app, &keys.join(""))?;
                        } else {
                            // #490: `keys` holds the send-keys arguments as
                            // separate tokens. Match each WHOLE token as a
                            // named key or send it verbatim: never split a
                            // token on whitespace, which destroyed spacing
                            // inside quoted arguments.
                            let parts: Vec<&str> = keys.iter().map(|s| s.as_str()).collect();
                            for key in parts.iter() {
                                // A user key (UserN, crate::user_keys) sends nothing to the pane
                                // (input-keys.c:676).
                                if crate::user_keys::parse(key).is_some() { continue; }
                                let key_upper = key.to_uppercase();
                                let normalized = match key_upper.as_str() {
                                    "ENTER" => "enter",
                                    "TAB" => "tab",
                                    "BTAB" | "BACKTAB" => "btab",
                                    "ESCAPE" | "ESC" => "esc",
                                    "SPACE" => "space",
                                    "BSPACE" | "BACKSPACE" => "backspace",
                                    "UP" => "up",
                                    "DOWN" => "down",
                                    "RIGHT" => "right",
                                    "LEFT" => "left",
                                    "HOME" => "home",
                                    "END" => "end",
                                    "PAGEUP" | "PPAGE" => "pageup",
                                    "PAGEDOWN" | "NPAGE" => "pagedown",
                                    "DELETE" | "DC" => "delete",
                                    "INSERT" | "IC" => "insert",
                                    _ => "",
                                };
                                if !normalized.is_empty() {
                                    send_key_to_active(&mut app, normalized)?;
                                } else if key_upper.starts_with("C-") || key_upper.starts_with("M-") || (key_upper.starts_with("F") && key_upper.len() >= 2 && key_upper[1..].chars().all(|c| c.is_ascii_digit())) {
                                    send_key_to_active(&mut app, &key.to_lowercase())?;
                                } else {
                                    // Plain text char: route through send_text_to_active (handles copy mode chars)
                                    send_text_to_active(&mut app, key)?;
                                }
                            }
                        }
                    } else if literal {
                        send_text_to_active(&mut app, &keys.join(""))?;
                    } else {
                        // #490: `keys` holds the send-keys arguments as
                        // separate tokens. A token either matches a named key
                        // in its entirety or is typed verbatim with its
                        // whitespace intact; a single separator space is
                        // still inserted between adjacent PLAIN tokens for
                        // backward compatibility with multi word scripts
                        // (strict tmux would concatenate them).
                        let parts: Vec<&str> = keys.iter().map(|s| s.as_str()).collect();
                        for (i, key) in parts.iter().enumerate() {
                            // A user key (UserN, crate::user_keys) sends nothing to the pane
                            // (input-keys.c:676), as tmux's send-keys User0 does.
                            if crate::user_keys::parse(key).is_some() { continue; }
                            let key_upper = key.to_uppercase();
                            let _is_special = matches!(key_upper.as_str(), 
                                "ENTER" | "TAB" | "BTAB" | "BACKTAB" | "ESCAPE" | "ESC" | "SPACE" | "BSPACE" | "BACKSPACE" |
                                "UP" | "DOWN" | "RIGHT" | "LEFT" | "HOME" | "END" |
                                "PAGEUP" | "PPAGE" | "PAGEDOWN" | "NPAGE" | "DELETE" | "DC" | "INSERT" | "IC" |
                                "F1" | "F2" | "F3" | "F4" | "F5" | "F6" | "F7" | "F8" | "F9" | "F10" | "F11" | "F12"
                            ) || key_upper.starts_with("C-") || key_upper.starts_with("M-") || key_upper.starts_with("S-");

                            // Named Enter shares the interactive pane transport. Keep
                            // overlays on their existing mode-aware path and -l literal.
                            if matches!(app.mode, Mode::Passthrough)
                                && crate::input::enter_key_modifiers(key).is_some()
                            {
                                send_key_to_active(&mut app, key)?;
                                continue;
                            }

                            // Issue #860: a pane in an extended key mode gets
                            // tmux's extended form of a modified key
                            // (input-keys.c input_key) instead of the legacy
                            // byte or record the arms below write.
                            if key_upper.starts_with("C-") || key_upper.starts_with("M-") || key_upper.starts_with("S-")
                                || key_upper == "BTAB" || key_upper == "BACKTAB"
                            {
                                if let Some(bytes) = crate::input::active_extended_named_key_bytes(&mut app, key) {
                                    send_text_to_active(&mut app, &String::from_utf8_lossy(&bytes))?;
                                    continue;
                                }
                            }

                            // Issue #1095: the record of a key whose legacy byte
                            // the host would misread (see server/mod.rs).
                            #[cfg(windows)]
                            if matches!(app.mode, Mode::Passthrough)
                                && crate::input::write_key_record_to_active(&mut app, key)
                            {
                                continue;
                            }

                            // copied from server/mod.rs run_server (4681f566):
                            // tmux reads modifiers in any order and case
                            // (key-string.c key_string_get_modifiers); the arms
                            // below match fixed prefixes, so a modified
                            // character key is respelled first: `M-C-a` wrote
                            // ESC C, `C-S-a` Ctrl+S, `M-Space` ESC S.
                            let canon = crate::input::canonical_modified_char_name(key);
                            let key: &str = canon.as_deref().unwrap_or(key);
                            let key_upper = key.to_uppercase();

                            match key_upper.as_str() {
                                // tmux input_key_vt10x: the meta prefix, then
                                // Space (0x20) or, with Ctrl, NUL
                                // (standard_map).  Escape takes the meta prefix
                                // too (#766).  Checked before the generic C-M-
                                // and M- arms, which would read the `S` or `E`.
                                "M-SPACE" => send_text_to_active(&mut app, "\x1b ")?,
                                "C-M-SPACE" => send_text_to_active(&mut app, "\x1b\x00")?,
                                "M-ESCAPE" => send_text_to_active(&mut app, "\x1b\x1b")?,
                                "ENTER" => send_text_to_active(&mut app, "\r")?,
                                "TAB" => send_text_to_active(&mut app, "\t")?,
                                "BTAB" | "BACKTAB" => send_text_to_active(&mut app, "\x1b[Z")?,
                                "ESCAPE" | "ESC" => send_text_to_active(&mut app, "\x1b")?,
                                "SPACE" => send_text_to_active(&mut app, " ")?,
                                "BSPACE" | "BACKSPACE" => send_text_to_active(&mut app, "\x7f")?,
                                // DECCKM app-cursor mode: SS3, not CSI (see crate::input::csi_cursor_to_ss3).
                                "UP" => send_key_to_active(&mut app, "up")?,
                                "DOWN" => send_key_to_active(&mut app, "down")?,
                                "RIGHT" => send_key_to_active(&mut app, "right")?,
                                "LEFT" => send_key_to_active(&mut app, "left")?,
                                "HOME" => send_key_to_active(&mut app, "home")?,
                                "END" => send_key_to_active(&mut app, "end")?,
                                "PAGEUP" | "PPAGE" => send_text_to_active(&mut app, "\x1b[5~")?,
                                "PAGEDOWN" | "NPAGE" => send_text_to_active(&mut app, "\x1b[6~")?,
                                "DELETE" | "DC" => send_text_to_active(&mut app, "\x1b[3~")?,
                                "INSERT" | "IC" => send_text_to_active(&mut app, "\x1b[2~")?,
                                "F1" => send_text_to_active(&mut app, "\x1bOP")?,
                                "F2" => send_text_to_active(&mut app, "\x1bOQ")?,
                                "F3" => send_text_to_active(&mut app, "\x1bOR")?,
                                "F4" => send_text_to_active(&mut app, "\x1bOS")?,
                                "F5" => send_text_to_active(&mut app, "\x1b[15~")?,
                                "F6" => send_text_to_active(&mut app, "\x1b[17~")?,
                                "F7" => send_text_to_active(&mut app, "\x1b[18~")?,
                                "F8" => send_text_to_active(&mut app, "\x1b[19~")?,
                                "F9" => send_text_to_active(&mut app, "\x1b[20~")?,
                                "F10" => send_text_to_active(&mut app, "\x1b[21~")?,
                                "F11" => send_text_to_active(&mut app, "\x1b[23~")?,
                                "F12" => send_text_to_active(&mut app, "\x1b[24~")?,
                                // Modifier + special key combos (C-Left, S-Right, C-M-Up, etc.)
                                // must be checked BEFORE the generic C-x / M-x single-char handlers.
                                s if crate::input::parse_modified_special_key(s).is_some() => {
                                    let seq = crate::input::parse_modified_special_key(s).unwrap();
                                    send_text_to_active(&mut app, &seq)?;
                                }
                                s if s.starts_with("C-M-") || s.starts_with("C-m-") => {
                                    if let Some(c) = key.chars().nth(4) {
                                        if let Some(ctrl) = crate::input::ctrl_char_send_keys_byte(c) {
                                            send_text_to_active(&mut app, &format!("\x1b{}", ctrl as char))?;
                                        }
                                    }
                                }
                                // Ctrl+Shift+<punctuation/digit> that collapses to a single
                                // C0 byte, e.g. Ctrl+/ delivered by ConPTY terminals
                                // (Alacritty, WezTerm) as "C-S--" (VK_OEM_MINUS + Ctrl +
                                // Shift).  It must reach the child as 0x1f (^_), matching
                                // Ctrl+_ and tmux, so neovim's Ctrl+/ comment toggle fires
                                // (issue #394).  This MUST precede the generic C- arm below,
                                // whose nth(2) extraction would otherwise read the 'S' and
                                // mis-send Ctrl+S.
                                s if (s.starts_with("C-S-") || s.starts_with("C-s-"))
                                    && s.chars().count() == 5
                                    && s.chars().nth(4).map_or(false, |c| !c.is_ascii_alphabetic()) =>
                                {
                                    if let Some(c) = s.chars().nth(4) {
                                        // Issue #623: Ctrl+Shift+<digit> (Far's folder
                                        // shortcuts) has no VT encoding either.
                                        #[cfg(windows)]
                                        let handled = match ctrl_key_record_seq_for_active(&mut app, c, true) {
                                            Some(seq) => {
                                                send_text_to_active(&mut app, &seq)?;
                                                crate::input::mark_win32_input_latched(&mut app);
                                                true
                                            }
                                            None => false,
                                        };
                                        #[cfg(not(windows))]
                                        let handled = false;
                                        if !handled {
                                            if let Some(ctrl) = crate::input::ctrl_char_send_keys_byte(c) {
                                                send_text_to_active(&mut app, &String::from(ctrl as char))?;
                                            }
                                        }
                                    }
                                }
                                // Ctrl+Space by name: a space cannot survive as the
                                // third character of "C-x" on a whitespace split
                                // command line, and the generic C- arm below would read
                                // the 'S' of "C-Space" and send Ctrl+S.  tmux byte: NUL.
                                // This match is on `key_upper`, so the only spelling
                                // that can ever arrive is "C-SPACE"; the mixed case
                                // forms alone never matched and `send-keys C-Space`
                                // wrote 0x13, an XOFF (issue #860).
                                "C-SPACE" => {
                                    #[cfg(windows)]
                                    let handled = match ctrl_key_record_seq_for_active(&mut app, ' ', false) {
                                        Some(seq) => {
                                            send_text_to_active(&mut app, &seq)?;
                                            crate::input::mark_win32_input_latched(&mut app);
                                            true
                                        }
                                        None => false,
                                    };
                                    #[cfg(not(windows))]
                                    let handled = false;
                                    if !handled {
                                        send_text_to_active(&mut app, "\x00")?;
                                    }
                                }
                                s if s.starts_with("C-") => {
                                    if let Some(c) = s.chars().nth(2) {
                                        let Some(ctrl) = crate::input::ctrl_char_send_keys_byte(c) else { continue };
                                        // On Windows with Win32 input mode, write the key as
                                        // a Win32 input mode escape sequence so ConPTY generates
                                        // a proper KEY_EVENT with VK + LEFT_CTRL_PRESSED (#305).
                                        #[cfg(windows)]
                                        {
                                            if c.is_ascii_alphabetic() {
                                                // Keep Ctrl+C on the legacy interrupt path:
                                                // raw 0x03 + the interrupt router. The router
                                                // runs BEFORE the byte: when it decides "raw
                                                // 0x03 only" it may strip PROCESSED_INPUT from
                                                // the pane console so conhost delivers the byte
                                                // as input instead of converting it into a
                                                // console-wide CTRL_C_EVENT that aborts a
                                                // booting WSL launch (#579).
                                                if ctrl == 0x03 {
                                                    // Issue #1156: in plain pane input the router may hand
                                                    // back a press that waits for conhost's own CTRL_C_EVENT
                                                    // from the byte (it holds the console lock meanwhile, so
                                                    // only that mode, where writing the byte takes no lock).
                                                    let verify = matches!(app.mode, Mode::Passthrough);
                                                    let mut press = None;
                                                    if let Some(win) = app.windows.get_mut(app.active_idx) {
                                                        // The console signal bypasses the pane
                                                        // writer, so it needs the input-off gate
                                                        // send_text_to_active applies to the byte.
                                                        if let Some(p) = active_pane_mut(&mut win.root, &win.active_path).filter(|p| p.accepts_input()) {
                                                            if p.child_pid.is_none() {
                                                                p.child_pid = crate::platform::mouse_inject::get_child_pid(&*p.child);
                                                            }
                                                            if let Some(pid) = p.child_pid {
                                                                let pr = crate::platform::mouse_inject::send_ctrl_c_event(pid, false);
                                                                if verify { press = Some(pr); }
                                                            }
                                                        }
                                                    }
                                                    send_text_to_active(&mut app, &String::from(ctrl as char))?;
                                                    if let Some(press) = press { press.byte_written(); }
                                                } else if !crate::input::active_pane_host_parses_win32_input(&mut app) {
                                                    // Issue #845: this pane's console host
                                                    // predates win32 input mode (it never
                                                    // asked for ?9001h) and would drop or
                                                    // print the record, so the key goes as
                                                    // tmux's control byte.
                                                    send_text_to_active(&mut app, &String::from(ctrl as char))?;
                                                } else {
                                                    let seq = crate::input::ctrl_letter_win32_seq(c)
                                                        .unwrap_or_else(|| String::from(ctrl as char));
                                                    send_text_to_active(&mut app, &seq)?;
                                                    // Writing this LATCHES the receiving ConPTY into
                                                    // win32 input mode for good: conhost stops
                                                    // dispatching a dangling ESC as the Escape key,
                                                    // so every later bare 0x1b would vanish (#588).
                                                    // Remember it, so a lone Escape is written in
                                                    // win32 form too from here on.
                                                    crate::input::mark_win32_input_latched(&mut app);
                                                }
                                            } else if let Some(seq) =
                                                ctrl_key_record_seq_for_active(&mut app, c, false)
                                            {
                                                // Issue #623: Ctrl+<digit> has no VT
                                                // encoding at all, so a record reading
                                                // pane (Far Manager) was handed the
                                                // bare digit and could not tell it from
                                                // an unmodified keypress.
                                                send_text_to_active(&mut app, &seq)?;
                                                crate::input::mark_win32_input_latched(&mut app);
                                            } else {
                                                send_text_to_active(&mut app, &String::from(ctrl as char))?;
                                            }
                                        }
                                        #[cfg(not(windows))]
                                        send_text_to_active(&mut app, &String::from(ctrl as char))?;
                                    }
                                }
                                s if s.starts_with("M-") => {
                                    if let Some(c) = key.chars().nth(2) {
                                        send_text_to_active(&mut app, &format!("\x1b{}", c))?;
                                    }
                                }
                                _ => {
                                    // Plain token: typed VERBATIM (#490: the
                                    // token's own whitespace is untouched).
                                    // Keep the historical single separator
                                    // space between two adjacent plain tokens
                                    // so existing multi word scripts like
                                    // `send-keys echo hi Enter` keep working.
                                    send_text_to_active(&mut app, key)?;
                                    if i + 1 < parts.len() {
                                        let next_upper = parts[i + 1].to_uppercase();
                                        let next_is_special = (matches!(app.mode, Mode::Passthrough)
                                            && crate::input::enter_key_modifiers(parts[i + 1]).is_some())
                                            || matches!(next_upper.as_str(),
                                            "ENTER" | "TAB" | "BTAB" | "BACKTAB" | "ESCAPE" | "ESC" | "SPACE" | "BSPACE" | "BACKSPACE" |
                                            "UP" | "DOWN" | "RIGHT" | "LEFT" | "HOME" | "END" |
                                            "PAGEUP" | "PPAGE" | "PAGEDOWN" | "NPAGE" | "DELETE" | "DC" | "INSERT" | "IC" |
                                            "F1" | "F2" | "F3" | "F4" | "F5" | "F6" | "F7" | "F8" | "F9" | "F10" | "F11" | "F12"
                                        ) || next_upper.starts_with("C-") || next_upper.starts_with("M-") || next_upper.starts_with("S-");
                                        if !next_is_special {
                                            send_text_to_active(&mut app, " ")?;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    echo_pending_until = Some(Instant::now());
                    if let Some(m) = overlay {
                        app.mode = m;
                    }
                }
                // copied from server/mod.rs run_server (line 4495 at 86a78100)
                CtrlReq::SendBytes(bytes) => {
                    send_bytes_to_active(&mut app, &bytes)?;
                }
                // copied from server/mod.rs run_server (line 4799 at 86a78100)
                CtrlReq::SendKeysX(cmd) => {
                    // A copy-mode key binding's `send-keys -X` (queued by
                    // input::run_copy_mode_binding, so the pane is in copy mode).
                    let _ = run_send_keys_x(&mut app, &cmd, 1);
                }
                // copied from server/mod.rs run_server (line 4804 at 86a78100)
                CtrlReq::SendKeysXRun { cmd, count, resp } => {
                    let outcome = run_send_keys_x(&mut app, &cmd, count);
                    if let Some(resp) = resp { let _ = resp.send(outcome); }
                }
                // copied from server/mod.rs run_server (line 4808 at 86a78100)
                CtrlReq::SetPaneInputOff { target, off, last, resp } => {
                    // select-pane -d / -e.  No hook: tmux returns from
                    // cmd-select-pane.c right after flipping the flag, before
                    // the activation that fires `after-select-pane`.
                    let outcome = set_pane_input_off(&mut app, target.as_ref(), off, last);
                    match resp {
                        Some(r) => { let _ = r.send(outcome); }
                        None => {
                            if let Err(e) = outcome {
                                app.status_message = Some((e, Instant::now(), None));
                            }
                        }
                    }
                    // `#{pane_input_off}` may be on the status line.
                    meta_dirty = true;
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (line 4825 at 86a78100)
                CtrlReq::SelectPane(dir, keep_zoom) => {
                    if let Some(cmds) = app.hooks.get("before-select-pane") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    let _pane_before = active_pane_identity(&app);
                    // Auto-unzoom when navigating to another pane (tmux behavior).
                    // For directional nav: unzoom first so compute_rects uses
                    // real geometry, then re-zoom only if focus didn't change.
                    // For other cases: only unzoom if focus actually changes.
                    // (fixes #46)
                    match dir.as_str() {
                        "U" | "D" | "L" | "R" => {
                            let focus_dir = match dir.as_str() {
                                "U" => FocusDir::Up, "D" => FocusDir::Down,
                                "L" => FocusDir::Left, _ => FocusDir::Right,
                            };
                            if keep_zoom {
                                let old_path = app.windows[app.active_idx].active_path.clone();
                                switch_with_copy_save(&mut app, |app| {
                                    move_focus_preserving_zoom(app, focus_dir);
                                });
                                if app.windows[app.active_idx].active_path != old_path {
                                    app.last_pane_path = old_path;
                                }
                            } else {
                                let was_zoomed = unzoom_if_zoomed(&mut app);
                                if was_zoomed {
                                // Zoom-aware: check direct neighbor or wrap target (tmux parity: unzoom+wrap).
                                let win = &app.windows[app.active_idx];
                                let mut rects: Vec<(Vec<usize>, ratatui::layout::Rect)> = Vec::new();
                                crate::tree::compute_rects(&win.root, app.last_window_area, &mut rects);
                                let active_idx = rects.iter().position(|(path, _)| *path == win.active_path);
                                let has_target = 
                                    if let Some(ai) = active_idx {
                                        let (_, arect) = &rects[ai];
                                        find_best_pane_in_direction(&rects, ai, arect, focus_dir, &[], &[])
                                            .or_else(|| find_wrap_target(&rects, ai, arect, focus_dir, &[], &[]))
                                            .is_some()
                                    } else { false };
                                    if has_target {
                                        let old_path = app.windows[app.active_idx].active_path.clone();
                                        switch_with_copy_save(&mut app, |app| {
                                            move_focus(app, focus_dir);
                                        });
                                        app.last_pane_path = old_path;
                                    } else {
                                        // No reachable pane (single-pane window): re-zoom
                                        toggle_zoom(&mut app);
                                    }
                                } else {
                                    let old_path = app.windows[app.active_idx].active_path.clone();
                                    switch_with_copy_save(&mut app, |app| {
                                        move_focus(app, focus_dir);
                                    });
                                    if app.windows[app.active_idx].active_path != old_path {
                                        app.last_pane_path = old_path;
                                    }
                                }
                            }
                        }
                        "last" => {
                            // select-pane -l: switch to last active pane.  The
                            // target (and the `no last pane` refusal) is
                            // decided in one place, `last_pane_path`, which is
                            // tmux's cmd-select-pane.c:165-177; the request
                            // that carries the diagnostic to the caller is
                            // `CtrlReq::LastPane` (#693 item 5).
                            let old_path = app.windows[app.active_idx].active_path.clone();
                            let target = last_pane_path(&app);
                            switch_with_copy_save(&mut app, |app| {
                                if let Some(t) = target {
                                    let win = &mut app.windows[app.active_idx];
                                    let tmp = win.active_path.clone();
                                    win.active_path = t;
                                    app.last_pane_path = tmp;
                                }
                            });
                            if app.windows[app.active_idx].active_path != old_path {
                                // Update MRU for the newly focused pane
                                let win = &mut app.windows[app.active_idx];
                                if let Some(pid) = get_active_pane_id(&win.root, &win.active_path) {
                                    crate::tree::touch_mru(&mut win.pane_mru, pid);
                                }
                                unzoom_if_zoomed(&mut app);
                            }
                        }
                        "mark" => {
                            // select-pane -m: mark the current pane
                            let win = &app.windows[app.active_idx];
                            if let Some(pid) = get_active_pane_id(&win.root, &win.active_path) {
                                app.marked_pane = Some((app.active_idx, pid));
                            }
                        }
                        "next" => {
                            // select-pane next: cycle to next pane (like Prefix+o / tmux -t :.+)
                            let old_path = app.windows[app.active_idx].active_path.clone();
                            switch_with_copy_save(&mut app, |app| {
                                let win = &app.windows[app.active_idx];
                                let mut pane_paths = Vec::new();
                                let mut path = Vec::new();
                                collect_pane_paths_server(&win.root, &mut path, &mut pane_paths);
                                if let Some(cur) = pane_paths.iter().position(|p| *p == win.active_path) {
                                    let next = (cur + 1) % pane_paths.len();
                                    let new_path = pane_paths[next].clone();
                                    let win = &mut app.windows[app.active_idx];
                                    app.last_pane_path = win.active_path.clone();
                                    win.active_path = new_path;
                                }
                            });
                            if app.windows[app.active_idx].active_path != old_path {
                                let win = &mut app.windows[app.active_idx];
                                if let Some(pid) = get_active_pane_id(&win.root, &win.active_path) {
                                    crate::tree::touch_mru(&mut win.pane_mru, pid);
                                }
                                unzoom_if_zoomed(&mut app);
                            }
                        }
                        "prev" => {
                            // select-pane prev: cycle to previous pane (tmux -t :.-)
                            let old_path = app.windows[app.active_idx].active_path.clone();
                            switch_with_copy_save(&mut app, |app| {
                                let win = &app.windows[app.active_idx];
                                let mut pane_paths = Vec::new();
                                let mut path = Vec::new();
                                collect_pane_paths_server(&win.root, &mut path, &mut pane_paths);
                                if let Some(cur) = pane_paths.iter().position(|p| *p == win.active_path) {
                                    let prev = (cur + pane_paths.len() - 1) % pane_paths.len();
                                    let new_path = pane_paths[prev].clone();
                                    let win = &mut app.windows[app.active_idx];
                                    app.last_pane_path = win.active_path.clone();
                                    win.active_path = new_path;
                                }
                            });
                            if app.windows[app.active_idx].active_path != old_path {
                                let win = &mut app.windows[app.active_idx];
                                if let Some(pid) = get_active_pane_id(&win.root, &win.active_path) {
                                    crate::tree::touch_mru(&mut win.pane_mru, pid);
                                }
                                unzoom_if_zoomed(&mut app);
                            }
                        }
                        "unmark" => {
                            // select-pane -M: clear the marked pane
                            app.marked_pane = None;
                        }
                        _ => {}
                    }
                    meta_dirty = true;
                    // tmux fires `after-select-pane` from the activation at
                    // cmd-select-pane.c:276, which line :269 skips when the
                    // pane did not move; `-m` and `-M` return earlier still
                    // (cmd-select-pane.c:100) and never reach it, and neither
                    // do `-e` and `-d` (:180), which are not this request at
                    // all but `CtrlReq::SetPaneInputOff`.
                    if active_pane_identity(&app) != _pane_before {
                        note_pane_focus_change(&app, &mut notify_events);
                        hook_event = Some("after-select-pane");
                    }
                }
                // copied from server/mod.rs run_server (line 5006 at 86a78100)
                CtrlReq::ListPanes(resp) => {
                    helpers::propagate_osc_titles(&mut app);
                    let mut output = String::new();
                    let win = &app.windows[app.active_idx];
                    fn collect_panes(node: &Node, panes: &mut Vec<(usize, u16, u16, vt100::MouseProtocolMode, vt100::MouseProtocolEncoding, bool, usize, usize)>) {
                        match node {
                            Node::Leaf(p) => {
                                let (mode, enc, alt, hist_rows, hist_bytes) = match p.term.lock() {
                                    Ok(term) => {
                                        let screen = term.screen();
                                        (screen.mouse_protocol_mode(), screen.mouse_protocol_encoding(), screen.alternate_screen(), screen.scrollback_filled(), screen.history_bytes())
                                    }
                                    Err(_) => {
                                        // Mutex poisoned: reader thread panicked.  Use safe defaults.
                                        (vt100::MouseProtocolMode::None, vt100::MouseProtocolEncoding::Default, false, 0, 0)
                                    }
                                };
                                panes.push((p.id, p.last_cols, p.last_rows, mode, enc, alt, hist_rows, hist_bytes));
                            }
                            Node::Split { children, .. } => {
                                for c in children { collect_panes(c, panes); }
                            }
                        }
                    }
                    let mut panes = Vec::new();
                    collect_panes(&win.root, &mut panes);
                    // A focused floating pane is the active pane (tmux makes it
                    // w->active), so the tiled pane behind it is not (#767).
                    let focused_float = win.floating_focus.filter(|fi| *fi < win.floating.len());
                    let active_pane_id = match focused_float {
                        Some(fi) => Some(win.floating[fi].id),
                        None => crate::tree::get_active_pane_id(&win.root, &win.active_path),
                    };
                    let tiled_count = panes.len();
                    for (pos, (id, cols, rows, _mode, _enc, _alt, hist_rows, hist_bytes)) in panes.iter().enumerate() {
                        let idx = pos + app.pane_base_index_of(app.active_idx);
                        let active_marker = if active_pane_id == Some(*id) { " (active)" } else { "" };
                        // The rows retained and the bytes they cost, like tmux.
                        // Both used to be faked (the limit, and a literal 0),
                        // which hid the scrollback growth behind issue #641.
                        output.push_str(&format!("{}: [{}x{}] [history {}/{}, {} bytes] %{}{}\n", idx, cols, rows, hist_rows, app.history_limit, hist_bytes, id, active_marker));
                    }
                    // Floating panes follow the tiled ones, in tmux's own
                    // default line: cmd-list-panes.c adds
                    // `#{?pane_floating_flag, #{pane_x},#{pane_y},#{pane_z}}`
                    // inside the size brackets (#767). They were not listed.
                    let nfloat = win.floating.len();
                    for (fi, fp) in win.floating.iter().enumerate() {
                        let idx = tiled_count + fi + app.pane_base_index_of(app.active_idx);
                        let (hist_rows, hist_bytes) = match fp.pane.term.lock() {
                            Ok(term) => (term.screen().scrollback_filled(), term.screen().history_bytes()),
                            Err(_) => (0, 0),
                        };
                        let (ox, oy) = if fp.border == "none" { (fp.x, fp.y) } else { (fp.x + 1, fp.y + 1) };
                        let px = win.area.x + ox;
                        let py = win.area.y + oy;
                        let pz = nfloat - 1 - fi;
                        let active_marker = if active_pane_id == Some(fp.id) { " (active)" } else { "" };
                        output.push_str(&format!("{}: [{}x{} {},{},{}] [history {}/{}, {} bytes] %{}{}\n",
                            idx, fp.pane.last_cols, fp.pane.last_rows, px, py, pz,
                            hist_rows, app.history_limit, hist_bytes, fp.id, active_marker));
                    }
                    let _ = resp.send(output);
                }
                // copied from server/mod.rs run_server (line 5070 at 86a78100)
                CtrlReq::ListPanesFormat(resp, fmt) => {
                    helpers::propagate_osc_titles(&mut app);
                    let text = format_list_panes(&app, &fmt, app.active_idx);
                    let _ = resp.send(text);
                }
                // copied from server/mod.rs run_server (line 5075 at 86a78100)
                CtrlReq::ListAllPanes(resp) => {
                    let mut output = String::new();
                    fn collect_all_panes(node: &Node, panes: &mut Vec<(usize, u16, u16)>) {
                        match node {
                            Node::Leaf(p) => { panes.push((p.id, p.last_cols, p.last_rows)); }
                            Node::Split { children, .. } => { for c in children { collect_all_panes(c, panes); } }
                        }
                    }
                    for (wi, win) in app.windows.iter().enumerate() {
                        let mut panes = Vec::new();
                        collect_all_panes(&win.root, &mut panes);
                        // Floating panes are panes of the window too (#767).
                        panes.extend(win.floating.iter().map(|fp| (fp.id, fp.pane.last_cols, fp.pane.last_rows)));
                        for (id, cols, rows) in panes {
                            output.push_str(&format!("{}:{}: %{} [{}x{}]\n", app.session_name, app.win_display_index(wi), id, cols, rows));
                        }
                    }
                    let _ = resp.send(output);
                }
                // copied from server/mod.rs run_server (line 5094 at 86a78100)
                CtrlReq::ListAllPanesFormat(resp, fmt) => {
                    let mut lines = Vec::new();
                    for wi in 0..app.windows.len() {
                        lines.push(format_list_panes(&app, &fmt, wi));
                    }
                    let _ = resp.send(lines.join("\n"));
                }
                // copied from server/mod.rs run_server (line 5769 at 86a78100)
                CtrlReq::DisplayMessage(resp, fmt, target_pane_idx, set_status_bar, duration_ms, client_sel, flags) => {
                    let fmt = if flags.literal { fmt } else { super::groups::group_fmt(&fmt) }; // shared: groups.rs
                    // Propagate OSC titles so #{pane_title} reflects latest state
                    helpers::propagate_osc_titles(&mut app);
                    // `-c` picks the client the client_* variables describe. A
                    // client tmux cannot find is not an error for this command
                    // (CMD_CLIENT_CANFAIL): the best client answers instead.
                    let client = client_sel.as_ref().and_then(|s| crate::format::resolve_client_sel(&app, s));
                    let result = if flags.literal {
                        fmt.clone()
                    } else {
                        crate::format::with_format_client(client, || if let Some(pane_idx) = target_pane_idx {
                            // -t targeting: evaluate format for the specific pane
                            // using PANE_POS_OVERRIDE so #{pane_active} reflects
                            // the REAL active pane, not the target (#113)
                            match pane_idx.checked_sub(app.pane_base_index_of(app.active_idx)) {
                                Some(pos) => crate::format::expand_format_for_pane(&fmt, &app, app.active_idx, pos),
                                None => String::new(),
                            }
                        } else {
                            expand_format(&fmt, &app)
                        })
                    };
                    if set_status_bar {
                        let shown_at = Instant::now();
                        app.status_message = Some((result.clone(), shown_at, duration_ms));
                        app.status_message_ignore_keys = flags.ignore_keys.then_some(shown_at);
                        state_dirty = true;
                    }
                    let _ = resp.send(result);
                }
                // copied from server/mod.rs run_server (line 5799 at 86a78100)
                CtrlReq::DisplayMessageById(resp, fmt, pane_id, set_status_bar, duration_ms, client_sel, flags) => {
                    let fmt = if flags.literal { fmt } else { super::groups::group_fmt(&fmt) }; // shared: groups.rs
                    // Bare %N pane targeting (#332): resolve the pane ID
                    // globally across all windows and expand the format with
                    // PANE_POS_OVERRIDE pointing at it.
                    helpers::propagate_osc_titles(&mut app);
                    let client = client_sel.as_ref().and_then(|s| crate::format::resolve_client_sel(&app, s));
                    let result = if flags.literal {
                        fmt.clone()
                    } else {
                        crate::format::with_format_client(client, || {
                            crate::format::expand_format_for_pane_by_id(&fmt, &app, pane_id)
                        })
                    };
                    if set_status_bar {
                        let shown_at = Instant::now();
                        app.status_message = Some((result.clone(), shown_at, duration_ms));
                        app.status_message_ignore_keys = flags.ignore_keys.then_some(shown_at);
                        state_dirty = true;
                    }
                    let _ = resp.send(result);
                }
                // copied from server/mod.rs run_server (line 5101 at 86a78100)
                CtrlReq::KillWindow => {
                    let active = app.active_idx;
                    kill_window_at(&mut app, active);
                    // Killing a window changes the active window and the window
                    // list, so resize the now-active window's panes and force a
                    // status-bar/window-list rebuild + push to attached clients.
                    // Without meta_dirty the cached window tabs stay stale and
                    // without state_dirty the no-change fast path skips the frame,
                    // leaving the bottom bar showing the killed window until the
                    // next input (issue #359). Mirrors every other structural
                    // mutation (new-window, kill-pane, select-window) and tmux's
                    // server_kill_window -> server_redraw_session_group.
                    resize_all_panes(&mut app);
                    meta_dirty = true;
                    state_dirty = true;
                    // A killed window leaves the session's window list, which
                    // is what tmux calls unlinking: session.c:349
                    // `session_detach` fires window-unlinked before it removes
                    // the winlink (issue #691).
                    notify_events.push("window-unlinked");
                    hook_event = Some("window-closed");
                }
                // copied from server/mod.rs run_server (line 5123 at 86a78100)
                CtrlReq::KillWindowTarget { win, win_is_id, name, all, resp } => {
                    // Resolve the target here, on live state. An unresolvable
                    // target must be an error, never a fallback to the active
                    // window: the old temp-focus-then-kill dance silently
                    // no-opped the focus on a bad name/index/@id and then
                    // killed whatever was focused (session death when it was
                    // the last window). tmux: "can't find window: X", kills
                    // nothing, exit 1.
                    let resolved = if let Some(w) = win {
                        if win_is_id {
                            app.windows.iter().position(|x| x.id == w)
                        } else {
                            app.win_pos(w)
                        }
                    } else if let Some(ref n) = name {
                        app.windows.iter().position(|x| x.name == *n)
                    } else {
                        Some(app.active_idx)
                    };
                    match resolved {
                        Some(pos) if all => {
                            // tmux cmd_kill_window_all (#938), as in run_server.
                            let killed = crate::commands::kill_windows_except(&mut app, pos);
                            if killed > 0 {
                                resize_all_panes(&mut app);
                                meta_dirty = true;
                                state_dirty = true;
                                for _ in 0..killed { notify_events.push("window-unlinked"); }
                                hook_event = Some("window-closed");
                            }
                            let _ = resp.send(Ok(()));
                        }
                        Some(pos) => {
                            kill_window_at(&mut app, pos);
                            resize_all_panes(&mut app);
                            meta_dirty = true;
                            state_dirty = true;
                            notify_events.push("window-unlinked");
                            hook_event = Some("window-closed");
                            let _ = resp.send(Ok(()));
                        }
                        None => {
                            let spec = if let Some(w) = win {
                                if win_is_id { format!("@{}", w) } else { w.to_string() }
                            } else {
                                name.clone().unwrap_or_default()
                            };
                            let msg = format!("can't find window: {}", spec);
                            // Surface in the status bar for attached clients,
                            // same convention as join-pane (#437).
                            app.status_message = Some((msg.clone(), Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                    }
                }
                // copied from server/mod.rs run_server (line 4339 at 86a78100)
                CtrlReq::FocusWindowCmd(wid) => { switch_with_copy_save(&mut app, |app| { if let Some(idx) = find_window_index_by_id(app, wid) { app.active_idx = idx; } }); resize_all_panes(&mut app); meta_dirty = true; }
                // copied from server/mod.rs run_server (line 4333 at 86a78100)
                CtrlReq::FocusPaneCmd(pid) => {
                    let old_path = app.windows[app.active_idx].active_path.clone();
                    switch_with_copy_save(&mut app, |app| { focus_pane_by_id(app, pid); });
                    if app.windows[app.active_idx].active_path != old_path { unzoom_if_zoomed(&mut app); }
                    meta_dirty = true;
                }
                // copied from server/mod.rs run_server (line 3540 at 86a78100)
                CtrlReq::FocusWindow(wid) => {
                    // wid is a display index (same as tmux window number), convert to internal array index
                    if let Some(internal_idx) = app.win_pos(wid) {
                        focus_window_at(&mut app, internal_idx);
                    }
                    meta_dirty = true;
                    hook_event = Some("after-select-window");
                }
                // copied from server/mod.rs run_server (line 3555 at 86a78100)
                CtrlReq::FocusWindowById(id) => {
                    if let Some(internal_idx) = app.windows.iter().position(|w| w.id == id) {
                        focus_window_at(&mut app, internal_idx);
                    }
                    meta_dirty = true;
                    hook_event = Some("after-select-window");
                }
                // One request for the whole `-t` of a `select-pane` (#691).
                // copied from server/mod.rs run_server (line 3548 at 86a78100)
                CtrlReq::FocusWindowByName(ref name) => {
                    if let Some(internal_idx) = app.windows.iter().position(|w| w.name == *name) {
                        focus_window_at(&mut app, internal_idx);
                    }
                    meta_dirty = true;
                    hook_event = Some("after-select-window");
                }
                // copied from server/mod.rs run_server (line 3651 at 86a78100)
                CtrlReq::FocusPane(pid) => {
                    let old_path = app.windows[app.active_idx].active_path.clone();
                    switch_with_copy_save(&mut app, |app| { focus_pane_by_id(app, pid); });
                    if app.windows[app.active_idx].active_path != old_path { unzoom_if_zoomed(&mut app); }
                    meta_dirty = true;
                }
                // copied from server/mod.rs run_server (line 4374 at 86a78100)
                CtrlReq::NextWindow => {
                    if let Some(cmds) = app.hooks.get("before-select-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    if !app.windows.is_empty() { switch_with_copy_save(&mut app, |app| { app.last_window_idx = app.active_idx; app.active_idx = (app.active_idx + 1) % app.windows.len(); }); resize_all_panes(&mut app); } meta_dirty = true; hook_event = Some("after-select-window");
                }
                // copied from server/mod.rs run_server (line 4378 at 86a78100)
                CtrlReq::PrevWindow => {
                    if let Some(cmds) = app.hooks.get("before-select-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    if !app.windows.is_empty() { switch_with_copy_save(&mut app, |app| { app.last_window_idx = app.active_idx; app.active_idx = (app.active_idx + app.windows.len() - 1) % app.windows.len(); }); resize_all_panes(&mut app); } meta_dirty = true; hook_event = Some("after-select-window");
                }
                // copied from server/mod.rs run_server (line 5820 at 86a78100)
                CtrlReq::LastWindow { resp } => {
                    match app.last_window_pos() {
                        Some(last) => {
                            switch_with_copy_save(&mut app, |app| {
                                let tmp = app.active_idx;
                                app.active_idx = last;
                                app.last_window_idx = tmp;
                            });
                            meta_dirty = true;
                            hook_event = Some("after-select-window");
                            if let Some(r) = resp { let _ = r.send(Ok(())); }
                        }
                        // cmd-select-window.c:118-120.  psmux exited 0 in
                        // silence here, with no window to go back to.
                        None => {
                            if let Some(r) = resp { let _ = r.send(Err("no last window".to_string())); }
                        }
                    }
                }
                // copied from server/mod.rs run_server (line 5839 at 86a78100)
                CtrlReq::LastPane { resp } => {
                    match last_pane_path(&app) {
                        Some(target) => {
                            switch_with_copy_save(&mut app, |app| {
                                let win = &mut app.windows[app.active_idx];
                                let tmp = win.active_path.clone();
                                win.active_path = target;
                                app.last_pane_path = tmp;
                            });
                            let win = &mut app.windows[app.active_idx];
                            if let Some(pid) = get_active_pane_id(&win.root, &win.active_path) {
                                crate::tree::touch_mru(&mut win.pane_mru, pid);
                            }
                            unzoom_if_zoomed(&mut app);
                            meta_dirty = true;
                            note_pane_focus_change(&app, &mut notify_events);
                            let _ = resp.send(Ok(()));
                        }
                        // cmd-select-pane.c:175-177.  psmux exited 0 in silence
                        // here (issue #693 item 5).
                        None => { let _ = resp.send(Err("no last pane".to_string())); }
                    }
                }
                // copied from server/mod.rs run_server (line 4382 at 86a78100)
                CtrlReq::RenameWindow(name) => {
                    if let Some(cmds) = app.hooks.get("before-rename-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // tmux parity (#552): the argument is a format, expanded
                    // against the target window (cmd-rename-window.c runs it
                    // through format_single_from_target). The temporary -t
                    // focus has already made the target the active window
                    // here, so #{window_name} etc. resolve against it :
                    // enabling idioms like `rename-window '#{b:pane_current_path}'`.
                    let name = expand_format(&name, &app);
                    let name = crate::util::clean_name(&name);
                    let win = &mut app.windows[app.active_idx]; win.name = name; win.manual_rename = true; meta_dirty = true;
                    // tmux window_set_name fires window-renamed on every
                    // rename, an unchanged name included.
                    notify_events.push("window-renamed");
                    hook_event = Some("after-rename-window");
                }
                // copied from server/mod.rs run_server (line 7711 at 86a78100)
                CtrlReq::ClientEnviron(env) => {
                    app.env_scopes.pending_client_environ = Some(env);
                }
                // copied from server/mod.rs run_server (line 7143 at 86a78100)
                CtrlReq::SetClientReadonly(cid, readonly) => {
                    if let Some(info) = app.client_registry.get_mut(&cid) {
                        info.readonly = readonly;
                    }
                }
                // copied from server/mod.rs run_server (line 8017 at
                // 4681f566), r27: refresh-client -f ignore-size (#825) used
                // to be dropped here, so the client still sized the window
                // and #{client_flags} never showed it.
                CtrlReq::SetClientIgnoreSize(cid, ignore) => {
                    let changed = if ignore {
                        app.client_registry.contains_key(&cid) && app.ignore_size_clients.insert(cid)
                    } else {
                        app.ignore_size_clients.remove(&cid)
                    };
                    if changed && crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                        resize_all_panes(&mut app);
                        state_dirty = true;
                        meta_dirty = true;
                    }
                }
                // copied from server/mod.rs run_server (line 7373 at 86a78100)
                CtrlReq::SetClientLastSession(cid, prev) => {
                    if let Some(info) = app.client_registry.get_mut(&cid) {
                        info.last_session = Some(prev);
                    }
                }
                // copied from server/mod.rs run_server (line 4403 at 86a78100)
                CtrlReq::WindowDump(wid, format, resp) => {
                    let result = if format == crate::types::WindowDumpFormat::Layout {
                        crate::layout::dump_window_layout_json(&mut app, wid)
                    } else {
                        crate::layout::dump_window_layout(&mut app, wid)
                            .and_then(|layout| {
                                let border_lines =
                                    crate::pane_style::window_value(
                                        &app,
                                        app.windows.iter().find(|w| w.id == wid),
                                        "pane-border-lines",
                                    )
                                    .map(str::to_string)
                                    .unwrap_or_else(|| options::get_option_value(&app, "pane-border-lines"));
                                let border_indicators =
                                    crate::pane_border::PaneBorderIndicators::parse(
                                        &options::get_option_value(
                                            &app,
                                            "pane-border-indicators",
                                        ),
                                    )
                                    .map_err(std::io::Error::other)?;
                                let window_index = app.windows
                                    .iter()
                                    .position(|window| window.id == wid)
                                    .ok_or_else(|| std::io::Error::other("window not found"))?;
                                let _async_fmt = crate::format::AsyncFormatGuard::new();
                                let pane_border_style = if app.pane_border_style.is_empty() {
                                    String::new()
                                } else {
                                    crate::format::expand_format_for_window(
                                        &app.pane_border_style,
                                        &app,
                                        window_index,
                                    )
                                };
                                let pane_active_border_style =
                                    if app.pane_active_border_style.is_empty() {
                                        String::new()
                                    } else {
                                        crate::format::expand_format_for_window(
                                            &app.pane_active_border_style,
                                            &app,
                                            window_index,
                                        )
                                    };
                                let floating_pane_focused =
                                    app.windows[window_index].floating_focus.is_some();
                                serde_json::to_string(&crate::types::PreviewWindowState {
                                    layout,
                                    border_lines,
                                    border_indicators,
                                    pane_border_style: Some(pane_border_style),
                                    pane_active_border_style: Some(pane_active_border_style),
                                    floating_pane_focused,
                                })
                                .map_err(std::io::Error::other)
                            })
                    };
                    let json = result.unwrap_or_else(|_| "{}".to_string());
                    let _ = resp.send(json);
                }
                // copied from server/mod.rs run_server (line 4398 at 86a78100)
                CtrlReq::WindowLayout(wid, resp) => {
                    let json = crate::util::window_layout_json(&app, wid)
                        .unwrap_or_else(|_| "{}".to_string());
                    let _ = resp.send(json);
                }
                // copied from server/mod.rs run_server (line 4460 at 86a78100)
                CtrlReq::SetPaneTitle(title) => {
                    let win = &mut app.windows[app.active_idx];
                    if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                        p.title_locked = !title.is_empty();
                        p.title = title;
                    }
                    meta_dirty = true;
                }
                // copied from server/mod.rs run_server (line 4459 at 86a78100)
                CtrlReq::ToggleSync => { app.sync_input = !app.sync_input; }
                // copied from server/mod.rs run_server (line 4372 at 86a78100)
                CtrlReq::SplitSetSizes(cid, path, sizes) => { if app.mouse_enabled { app.latest_client_id = Some(cid); handle_split_set_sizes(&mut app, &path, &sizes); state_dirty = true; meta_dirty = true; echo_pending_until = Some(Instant::now()); } }
                // copied from server/mod.rs run_server (line 4373 at 86a78100)
                CtrlReq::SplitResizeDone(cid) => { if app.mouse_enabled { app.latest_client_id = Some(cid); handle_split_resize_done(&mut app); state_dirty = true; meta_dirty = true; } }
                // copied from server/mod.rs run_server (line 4982 at 86a78100)
                CtrlReq::SelectWindow(idx) => {
                    if let Some(cmds) = app.hooks.get("before-select-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    if let Some(internal_idx) = app.win_pos(idx) {
                        if internal_idx != app.active_idx {
                            switch_with_copy_save(&mut app, |app| {
                                app.last_window_idx = app.active_idx;
                                app.active_idx = internal_idx;
                            });
                            // Clear activity/bell/silence flags on the newly
                            // focused window.  This request is now the only one
                            // a `select-window -t <index>` sends (#690), so the
                            // clearing FocusWindow used to do has to happen
                            // here or a selected window would keep its alert.
                            if let Some(win) = app.windows.get_mut(internal_idx) {
                                win.activity_flag = false;
                                win.bell_flag = false;
                                win.silence_flag = false;
                            }
                            resize_all_panes(&mut app);
                        }
                    }
                    meta_dirty = true;
                    hook_event = Some("after-select-window");
                }
                // copied from server/mod.rs run_server (line 8005 at 86a78100)
                CtrlReq::ScopeSessionListing(resp, text, global, mark_inherited) => {
                    let _ = resp.send(crate::server::options::scope_session_listing(&app, &text, global, mark_inherited));
                }
                // copied from server/mod.rs run_server (line 8002 at 86a78100)
                CtrlReq::SetUserOption { scope, option, value, unset, append, only_if_unset, quiet, resp } => {
                    let reply = crate::server::options::apply_set_user_option(
                        &mut app, scope, &option, &value, unset, append, only_if_unset, quiet,
                    );
                    // The status line and the border formats read them.
                    meta_dirty = true;
                    state_dirty = true;
                    let _ = resp.send(reply);
                }
                CtrlReq::UserOptionListing(resp, table, values_only) => {
                    let _ = resp.send(crate::server::options::render_user_option_listing(&app, table, values_only));
                }
                CtrlReq::ShowOptionsFormat(request, resp) => {
                    let _ = resp.send(crate::server::show_format::render(&app, &request));
                }
                CtrlReq::SessionOptionQuery(resp, name, global) => {
                    let _ = resp.send(crate::server::options::session_option_query(&app, &name, global));
                }
                // copied from server/mod.rs run_server (line 6107 at 86a78100)
                CtrlReq::SetOption(option, value) => {
                    if apply_set_option(&mut app, &option, &value, false).is_ok() {
                        app.user_set_options.insert(option.clone());
                        // Reconcile the warm pane with the new option value.
                        // All option-driven warm-pane lifecycle decisions
                        // route through this single module, see #271.
                        let sync = crate::warm_pane_sync::for_option_change(&option, &app);
                        crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                        // pane-border-status changes the effective content height (#288)
                        if option == "pane-border-status" || option == "pane-border-type" {
                            resize_all_panes(&mut app);
                        }
                        if option == "window-size" && crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                            resize_all_panes(&mut app);
                        }
                        meta_dirty = true;
                        state_dirty = true;
                    }
                }
                // copied from server/mod.rs run_server (line 6197 at 86a78100)
                CtrlReq::SetOptionAppend(option, value) => {
                    // Append to existing option value
                    if option.starts_with('@') {
                        let existing = app.global_session_user_options.get(&option).cloned().unwrap_or_default();
                        app.global_session_user_options.insert(option, format!("{}{}", existing, value));
                    } else {
                        match option.as_str() {
                            // ARRAY option: `-a` appends an item (see the
                            // sibling arm in the main request loop).
                            name if crate::command_alias::is_alias_option(name) => {
                                let _ = crate::command_alias::write(&app.command_aliases).set(name, &value, true);
                            }
                            name if crate::server::options::is_stored_array_option(name) => {
                                let _ = crate::server::options::set_array_option(&mut app, name, &value, true);
                            }
                            "status-left" => { app.status_left.push_str(&value); }
                            "status-right" => { app.status_right.push_str(&value); }
                            "status-style" => { app.status_style.push_str(&value); }
                            // A colour is set, not appended to (options.c:1303-1305).
                            "status-bg" | "status-fg" => {
                                let _ = apply_set_option(&mut app, &option, &value, true);
                            }
                            "pane-border-style" => { app.pane_border_style.push_str(&value); }
                            "pane-active-border-style" => { app.pane_active_border_style.push_str(&value); }
                            "pane-border-hover-style" => { app.pane_border_hover_style.push_str(&value); }
                            "window-style" | "window-active-style" => {
                                app.builtin_text_options
                                    .entry(option.clone())
                                    .or_default()
                                    .push_str(&value);
                                app.user_set_options.insert(option.clone());
                                state_dirty = true;
                            }
                            "window-status-format" => { app.window_status_format.push_str(&value); }
                            "window-status-current-format" => { app.window_status_current_format.push_str(&value); }
                            _ => {}
                        }
                    }
                }
                // copied from server/mod.rs run_server (line 6245 at 86a78100)
                CtrlReq::SetOptionOnlyIfUnset(option, value, resp) => {
                    let already_set = if option.starts_with('@') {
                        app.global_session_user_options.contains_key(&option)
                    } else {
                        app.user_set_options.contains(&option)
                    };
                    if already_set {
                        // tmux does not merely skip the write, it FAILS:
                        // cmd-set-option.c prints `already set: <name>` through
                        // cmdq_error and returns CMD_RETURN_ERROR unless -q.
                        // psmux swallowed the refusal on every route, so `-o`
                        // could not answer the only question it exists to ask
                        // (#619 follow up). A -q caller passes no channel and
                        // still gets the silent exit 0 tmux gives it.
                        if let Some(r) = resp {
                            let _ = r.send(format!("ERROR: already set: {}", option));
                        }
                    } else {
                        if apply_set_option(&mut app, &option, &value, false).is_ok() {
                            app.user_set_options.insert(option.clone());
                            meta_dirty = true;
                            state_dirty = true;
                            if let Some(r) = resp {
                                let _ = r.send(String::new());
                            }
                        }
                    }
                }
                // copied from server/mod.rs run_server (line 6143 at 86a78100)
                CtrlReq::SetOptionQuiet(option, value, quiet) => {
                    if apply_set_option(&mut app, &option, &value, quiet).is_ok() {
                        app.user_set_options.insert(option.clone());
                        // Reconcile the warm pane with the new option value.
                        // Replaces the prior inline default-shell-only kill
                        // (#99) with a uniform table-driven policy that
                        // also covers history-limit (#271), allow-predictions,
                        // default-terminal, and claude-code-* options.
                        let sync = crate::warm_pane_sync::for_option_change(&option, &app);
                        crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                        // pane-border-status changes the effective content height (#288)
                        if option == "pane-border-status" || option == "pane-border-type" {
                            resize_all_panes(&mut app);
                        }
                        if option == "window-size" && crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                            resize_all_panes(&mut app);
                        }
                        meta_dirty = true;
                        state_dirty = true;
                    }
                }
                // copied from server/mod.rs run_server (line 6233 at 86a78100)
                CtrlReq::SetOptionToggle(option) => {
                    // `set -g <bool-option>` with no value flips it (#535).
                    // Only the server knows the current value, so the flip has
                    // to happen here rather than client-side.
                    if crate::server::options::toggle_option(&mut app, &option) {
                        app.user_set_options.insert(option.clone());
                        let sync = crate::warm_pane_sync::for_option_change(&option, &app);
                        crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                        meta_dirty = true;
                        state_dirty = true;
                    }
                }
                // copied from server/mod.rs run_server (line 6170 at 86a78100)
                CtrlReq::SetOptionUnset(option) => {
                    // Restore the table default, or remove an @user-option.
                    //
                    // This arm used to carry a hand written restore table of
                    // about thirty options with a `_ => {}` catch all, so an
                    // option it had never heard of kept its value: `set -s
                    // default-terminal xterm-256color` then `set -su
                    // default-terminal` still read xterm-256color, and every
                    // -u on status-left restored `psmux:#I` where a fresh
                    // server reports `[#S] `. The one restore table now lives
                    // in OPTION_CATALOG, which
                    // tests-rs/test_option_default_parity.rs already pins to a
                    // freshly constructed AppState (#619 follow up).
                    crate::server::options::reset_option_to_default(&mut app, &option);
                    // The value moved, so reconcile the warm pane the same way
                    // a plain set does (default-shell, history-limit and the
                    // claude-code-* options all matter here).
                    let sync = crate::warm_pane_sync::for_option_change(&option, &app);
                    crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                    meta_dirty = true;
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (line 5977 at 86a78100)
                CtrlReq::SetPaneOption {
                    target,
                    option,
                    value,
                    unset,
                    append,
                    only_if_unset,
                    quiet,
                    resp,
                } => {
                    // #613 `@mouse-force`, #580 `remain-on-exit` and every
                    // `@name` user option (#728) share one writer with the
                    // command prompt and config routes.
                    let reply = crate::server::options::apply_set_pane_option(
                        &mut app, &target, &option, &value, unset, append, only_if_unset, quiet,
                    );
                    if reply.is_empty() {
                        // A user option can feed the status line or a border
                        // format, so a write must reach attached clients.
                        meta_dirty = true;
                        state_dirty = true;
                    }
                    let _ = resp.send(reply);
                }
                // copied from server/mod.rs run_server (line 7990 at 86a78100)
                CtrlReq::SetSessionOption { option, value, unset, append, only_if_unset, quiet, resp } => {
                    let reply = crate::server::options::apply_set_session_option(
                        &mut app, &option, &value, unset, append, only_if_unset, quiet,
                    );
                    // The value the session uses may have moved, so reconcile
                    // the warm pane and redraw, as the global setter does.
                    let sync = crate::warm_pane_sync::for_option_change(&option, &app);
                    crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                    meta_dirty = true;
                    state_dirty = true;
                    let _ = resp.send(reply);
                }
                // copied from server/mod.rs run_server (line 8008 at 86a78100)
                CtrlReq::SetWindowOption { target, option, value, unset, append, only_if_unset, quiet, resp } => {
                    let reply = crate::server::options::apply_set_window_option(
                        &mut app, &target, &option, &value, unset, append, only_if_unset, quiet,
                    );
                    // A window option can change what the status bar and the
                    // layout draw (window-status-*, main-pane-*), so the frame
                    // has to be rebuilt, not just the value stored.
                    meta_dirty = true;
                    state_dirty = true;
                    let _ = resp.send(reply);
                }
                // copied from server/mod.rs run_server (line 7979 at 86a78100)
                CtrlReq::ShowOptionValue(resp, name) => {
                    let val = get_option_value(&app, &name);
                    let _ = resp.send(val);
                }
                CtrlReq::ShowArrayOption(resp, name, values_only, global, mark_inherited) => {
                    let _ = resp.send(crate::server::options::array_option_show_lines_scoped(&app, &name, values_only, global, mark_inherited));
                }
                CtrlReq::ShowPaneColours { resp, option, scope, target, inherited, values_only } => {
                    let _ = resp.send(crate::pane_colours::show(&app, scope, &target, &option, inherited, values_only));
                }
                // copied from server/mod.rs run_server (line 6278 at 86a78100)
                CtrlReq::ShowOptions(resp) => {
                    let mut output = String::new();
                    output.push_str(&format!("prefix {}\n", crate::config::format_option_key(&app.prefix_key)));
                    if let Some(ref p2) = app.prefix2_key {
                        output.push_str(&format!("prefix2 {}\n", format_key_binding(p2)));
                    }
                    output.push_str(&format!("base-index {}\n", app.window_base_index));
                    output.push_str(&format!("pane-base-index {}\n", app.pane_base_index));
                    output.push_str(&format!("escape-time {}\n", app.escape_time_ms));
                    output.push_str(&format!("mouse {}\n", if app.mouse_enabled { "on" } else { "off" }));
                    output.push_str(&format!("scroll-enter-copy-mode {}\n", if app.scroll_enter_copy_mode { "on" } else { "off" }));
                    output.push_str(&format!("mouse-drag-enter-copy-mode {}\n", if app.mouse_drag_enter_copy_mode { "on" } else { "off" }));
                    output.push_str(&format!("ctrl-wheel-zoom {}\n", if app.ctrl_wheel_zoom { "on" } else { "off" }));
                    output.push_str(&format!("pwsh-mouse-selection {}\n", if app.pwsh_mouse_selection { "on" } else { "off" }));
                    output.push_str(&format!("mouse-selection {}\n", if app.mouse_selection { "on" } else { "off" }));
                    output.push_str(&format!("mouse-selection-force {}\n", if app.mouse_selection_force { "on" } else { "off" }));
                    output.push_str(&format!("paste-detection {}\n", if app.paste_detection { "on" } else { "off" }));
                    output.push_str(&format!("choose-tree-preview {}\n", if app.choose_tree_preview { "on" } else { "off" }));
                    output.push_str(&format!("status {}\n", if app.status_visible { "on" } else { "off" }));
                    output.push_str(&format!("status-position {}\n", app.status_position));
                    output.push_str(&format!("status-left \"{}\"\n", app.status_left));
                    output.push_str(&format!("status-right \"{}\"\n", app.status_right));
                    output.push_str(&format!("history-limit {}\n", app.history_limit));
                    output.push_str(&format!("display-time {}\n", app.display_time_ms));
                    output.push_str(&format!("display-panes-time {}\n", app.display_panes_time_ms));
                    // #606: repeat-time answered `show-options -g repeat-time`
                    // but was missing from this full dump, so the obvious way
                    // to check it (`show-options -g | findstr repeat`) said the
                    // option did not exist. Same shape as #559 for
                    // monitor-silence.
                    output.push_str(&format!("repeat-time {}\n", app.repeat_time_ms));
                    // #608: this dump is hand written, so a new option is
                    // invisible to a bare `show-options -g` unless it is listed
                    // here as well as in get_option_value. Same trap as #606.
                    output.push_str(&format!("priority {}\n", app.priority));
                    output.push_str(&format!("mode-keys {}\n", app.mode_keys));
                    output.push_str(&format!("focus-events {}\n", if app.focus_events { "on" } else { "off" }));
                    output.push_str(&format!("program-status {}\n", if app.program_status { "on" } else { "off" }));
                    output.push_str(&format!("renumber-windows {}\n", if app.renumber_windows { "on" } else { "off" }));
                    output.push_str(&format!("automatic-rename {}\n", if app.automatic_rename { "on" } else { "off" }));
                    output.push_str(&format!("monitor-activity {}\n", if app.monitor_activity { "on" } else { "off" }));
                    // #559: monitor-silence was queryable one-by-one but absent
                    // from this full dump, so `show-options -g | grep monitor`
                    // looked like the option had been silently dropped.
                    output.push_str(&format!("monitor-silence {}\n", app.monitor_silence));
                    output.push_str(&format!("synchronize-panes {}\n", if app.sync_input { "on" } else { "off" }));
                    output.push_str(&format!("remain-on-exit {}\n", app.remain_on_exit.as_str()));
                    output.push_str(&format!("destroy-unattached {}\n", if app.destroy_unattached { "on" } else { "off" }));
                    output.push_str(&format!("exit-empty {}\n", if app.exit_empty { "on" } else { "off" }));
                    output.push_str(&format!("set-titles {}\n", if app.set_titles { "on" } else { "off" }));
                    if !app.set_titles_string.is_empty() {
                        output.push_str(&format!("set-titles-string \"{}\"\n", app.set_titles_string));
                    }
                    output.push_str(&format!(
                        "prediction-dimming {}\n",
                        if app.prediction_dimming { "on" } else { "off" }
                    ));
                    output.push_str(&format!("allow-predictions {}\n", if app.allow_predictions { "on" } else { "off" }));
                    output.push_str(&format!("cursor-style {}\n", std::env::var("PSMUX_CURSOR_STYLE").unwrap_or_else(|_| "default".to_string())));
                    output.push_str(&format!("cursor-blink {}\n", if crate::rendering::cursor_blink_option()
                        .unwrap_or(crate::rendering::CURSOR_BLINK_DEFAULT_BLINKS) { "on" } else { "off" }));
                    {
                        let shell_val = if app.default_shell.is_empty() {
                            crate::pane::cached_shell().unwrap_or("pwsh.exe").to_string()
                        } else {
                            app.default_shell.clone()
                        };
                        output.push_str(&format!("default-shell {}\n", shell_val));
                    }
                    output.push_str(&format!("default-size {}\n",
                        crate::util::quote_arg_if_needed(&app.default_size)));
                    // Quoted the way tmux shows it: the default holds `"` and
                    // `\`, which go escaped inside the quotes (#862).
                    output.push_str(&format!("word-separators {}\n",
                        crate::util::quote_arg_if_needed(&app.word_separators)));
                    // tmux lists key-table with its root default; the value
                    // itself lives in builtin_text_options, skipped in the loop below.
                    output.push_str(&format!("key-table {}\n",
                        crate::util::quote_arg_if_needed(helpers::default_key_table(&app))));
                    if !app.pane_border_style.is_empty() {
                        output.push_str(&format!("pane-border-style \"{}\"\n", app.pane_border_style));
                    }
                    if !app.pane_active_border_style.is_empty() {
                        output.push_str(&format!("pane-active-border-style \"{}\"\n", app.pane_active_border_style));
                    }
                    if !app.pane_border_hover_style.is_empty() {
                        output.push_str(&format!("pane-border-hover-style \"{}\"\n", app.pane_border_hover_style));
                    }
                    if !app.status_style.is_empty() {
                        output.push_str(&format!("status-style \"{}\"\n", app.status_style));
                    }
                    output.push_str(&format!("status-bg {}\n", app.status_bg));
                    output.push_str(&format!("status-fg {}\n", app.status_fg));
                    if !app.status_left_style.is_empty() {
                        output.push_str(&format!("status-left-style \"{}\"\n", app.status_left_style));
                    }
                    if !app.status_right_style.is_empty() {
                        output.push_str(&format!("status-right-style \"{}\"\n", app.status_right_style));
                    }
                    output.push_str(&format!("status-interval {}\n", app.status_interval));
                    output.push_str(&format!("status-justify {}\n", app.status_justify));
                    output.push_str(&format!("window-status-format \"{}\"\n", app.window_status_format));
                    output.push_str(&format!("window-status-current-format \"{}\"\n", app.window_status_current_format));
                    if !app.window_status_style.is_empty() {
                        output.push_str(&format!("window-status-style \"{}\"\n", app.window_status_style));
                    }
                    if !app.window_status_current_style.is_empty() {
                        output.push_str(&format!("window-status-current-style \"{}\"\n", app.window_status_current_style));
                    }
                    if !app.window_status_activity_style.is_empty() {
                        output.push_str(&format!("window-status-activity-style \"{}\"\n", app.window_status_activity_style));
                    }
                    if !app.message_style.is_empty() {
                        output.push_str(&format!("message-style \"{}\"\n", app.message_style));
                    }
                    if !app.message_command_style.is_empty() {
                        output.push_str(&format!("message-command-style \"{}\"\n", app.message_command_style));
                    }
                    if !app.mode_style.is_empty() {
                        output.push_str(&format!("mode-style \"{}\"\n", app.mode_style));
                    }
                    // The built in options kept as text. The @user options
                    // are a request of their own (UserOptionListing), since
                    // the flags pick their table.
                    for (key, val) in &app.builtin_text_options {
                        if key == "key-table" { continue; }
                        output.push_str(&format!("{} \"{}\"\n", key, val));
                    }
                    // New options
                    output.push_str(&format!("main-pane-width {}\n", app.main_pane_width));
                    output.push_str(&format!("main-pane-height {}\n", app.main_pane_height));
                    output.push_str(&format!("status-left-length {}\n", app.status_left_length));
                    output.push_str(&format!("status-right-length {}\n", app.status_right_length));
                    output.push_str(&format!("window-size {}\n", app.window_size));
                    output.push_str(&format!("allow-passthrough {}\n", app.allow_passthrough));
                    output.push_str(&format!("sixel {}\n", app.sixel.as_str()));
                    output.push_str(&format!("set-clipboard {}\n", app.set_clipboard));
                    if !app.copy_command.is_empty() {
                        output.push_str(&format!("copy-command \"{}\"\n", app.copy_command));
                    }
                    output.push_str(&format!("allow-rename {}\n", if app.allow_rename { "on" } else { "off" }));
                    output.push_str(&format!("allow-set-title {}\n", if app.allow_set_title { "on" } else { "off" }));
                    output.push_str(&format!("bell-action {}\n", app.bell_action));
                    output.push_str(&format!("activity-action {}\n", app.activity_action));
                    output.push_str(&format!("silence-action {}\n", app.silence_action));
                    // One line per element, as tmux lists an array
                    // (cmd-show-options.c:156-192).
                    output.push_str(&app.update_environment.show_lines("update-environment", false));
                    if let Some(ref group) = app.session_group {
                        output.push_str(&format!("session-group \"{}\"\n", group));
                    }
                    let aliases = crate::command_alias::read(&app.command_aliases);
                    if !aliases.is_empty() {
                        output.push_str(&aliases.show_lines(false));
                    }
                    let _ = resp.send(output);
                }
                // copied from server/mod.rs run_server (line 7983 at 86a78100)
                CtrlReq::ShowWindowOptionValue(resp, name, target) => {
                    let val = crate::server::options::window_option_value_for_target(&app, &name, &target);
                    let _ = resp.send(val);
                }
                // copied from server/mod.rs run_server (line 8022 at 86a78100)
                CtrlReq::ShowWindowOptionsFor(resp, target, listing) => {
                    let index = crate::server::options::resolve_option_target_window(&app, &target).ok();
                    let _ = resp.send(crate::server::options::render_window_options_for(
                        &app, index, listing,
                    ));
                }
                // copied from server/mod.rs run_server (line 7987 at 86a78100)
                CtrlReq::UserOptionLookup(resp, name, target, table) => {
                    let _ = resp.send(crate::server::options::lookup_user_option(&app, &name, &target, table));
                }
                // copied from server/mod.rs run_server (line 7700 at 86a78100)
                CtrlReq::SetEnvironment(args) => {
                    // tmux global vs session scopes, removal markers and
                    // hidden entries (#775); the process environment stays
                    // equal to what a new child inherits.
                    crate::environ::apply_set(&mut app.environment, &mut app.env_scopes, &args);
                    // Env vars affect the child shell's process state,
                    // which can't be patched in place: must respawn.
                    // Centralised through warm_pane_sync (#137 / #271).
                    let sync = crate::warm_pane_sync::for_env_change();
                    crate::warm_pane_sync::apply(&mut app, &*pty_system, sync);
                }
                // copied from server/mod.rs run_server (line 7714 at 86a78100)
                CtrlReq::ShowEnvironment(args, resp) => {
                    let _ = resp.send(crate::environ::show(&app.environment, &app.env_scopes, &args));
                }
                // copied from server/mod.rs run_server (line 7737 at 86a78100)
                CtrlReq::ShowHooks(args, resp) => {
                    let output = crate::show_hooks::format_show_hooks(&app.hooks, &crate::show_hooks::ShowHooksArgs::parse(&args));
                    let _ = resp.send(output);
                }
                // copied from server/mod.rs run_server (line 7717 at 86a78100)
                CtrlReq::SetHook(hook, cmd) => {
                    // Replace (not append) to match tmux semantics, prevents
                    // duplicate hooks on config reload (issue #133).
                    app.hooks.insert(hook, vec![cmd]);
                }
                // copied from server/mod.rs run_server (line 7722 at 86a78100)
                CtrlReq::AppendHook(hook, cmd) => {
                    // -a/-ga: append to existing hook list so multiple
                    // plugins can register separate handlers (tmux semantics).
                    // Skip an identical command that is already registered: a
                    // config re-sourced N times (e.g. a plugin panel firing
                    // "Configuration reloaded" repeatedly) would otherwise
                    // accumulate N copies of the same handler and fire all of
                    // them every tick, spawning a runaway of processes for a
                    // status-interval run-shell hook (issue #459). This mirrors
                    // the replace path's dedup guard for issue #133.
                    let entry = app.hooks.entry(hook).or_insert_with(Vec::new);
                    if !entry.contains(&cmd) {
                        entry.push(cmd);
                    }
                }
                // copied from server/mod.rs run_server (line 7753 at 86a78100)
                CtrlReq::RemoveHook(hook) => {
                    app.hooks.remove(&hook);
                }
                // copied from server/mod.rs run_server (line 6054 at 86a78100)
                CtrlReq::BindKey(table_name, key, command, repeat, note) => {
                    if let Some(kc) = crate::config::parse_bind_key_string(&key) {
                        let kc = normalize_key_for_binding(kc);
                        // Support `\;` chaining in server-side bind-key
                        let sub_cmds = crate::config::bind_commands(&app.command_aliases, &command);
                        let action = if sub_cmds.len() > 1 {
                            Some(Action::CommandChain(sub_cmds))
                        } else {
                            sub_cmds.first().and_then(|c| parse_command_to_action(c))
                        };
                        if let Some(act) = action {
                            let table = app.key_tables.entry(table_name).or_default();
                            table.retain(|b| b.key != kc);
                            table.push(Bind { key: kc, action: act, repeat, note });
                        }
                    }
                    meta_dirty = true;
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (line 6078 at 86a78100)
                CtrlReq::UnbindKey(key, table, resp) => {
                    let result = helpers::unbind_key_request(&mut app, &key, table);
                    if let Some(resp) = resp {
                        let _ = resp.send(result);
                    }
                    meta_dirty = true;
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (line 6086 at 86a78100)
                CtrlReq::UnbindAll => {
                    // `unbind-key -a` with no table: the prefix table only,
                    // as tmux cmd-unbind-key.c.
                    crate::config::unbind_all_in_table(&mut app, "prefix");
                    app.defaults_suppressed = true;
                    meta_dirty = true;
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (line 6094 at 86a78100)
                CtrlReq::UnbindAllInTable(table) => {
                    crate::config::unbind_all_in_table(&mut app, &table);
                    meta_dirty = true;
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (line 6099 at 86a78100)
                CtrlReq::ListKeys(resp) => {
                    // Key tables plus the built-in copy-mode keys (tmux lists
                    // its copy-mode defaults, key-bindings.c).
                    let entries = crate::config::list_keys_entries(&app);
                    let user_iter = entries.iter().map(|(t, k, c, r)| (t.as_str(), k.clone(), c.clone(), *r));
                    let output = help::build_list_keys_output(user_iter, app.defaults_suppressed);
                    let _ = resp.send(output);
                }
                // copied from server/mod.rs run_server (line 6073 at 86a78100)
                CtrlReq::ListKeyNotes(resp, table, all, key) => {
                    let _ = resp.send(crate::config::list_key_notes(
                        &app, table.as_deref(), all, key.as_deref(),
                    ));
                }
                // copied from server/mod.rs run_server (line 8296 at 86a78100)
                CtrlReq::StatusMessage(msg) => {
                    app.status_message = Some((msg, std::time::Instant::now(), None));
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (CtrlReq::LockClient,
                // SuspendClient, ClearPromptHistory and ShowPromptHistory at
                // 81b83b40). Refused before, so a binding or the prompt said
                // "not supported in shared server mode yet" for each, and
                // show-prompt-history opened no popup.
                CtrlReq::LockClient => {
                    app.status_message = Some(("lock: not available on Windows".to_string(), std::time::Instant::now(), None));
                    state_dirty = true;
                }
                CtrlReq::SuspendClient => {
                    app.status_message = Some(("suspend: not available on Windows".to_string(), std::time::Instant::now(), None));
                    state_dirty = true;
                }
                CtrlReq::ClearPromptHistory => {
                    app.command_history.clear();
                    app.command_history_idx = 0;
                }
                CtrlReq::ShowPromptHistory(persistent) => {
                    if persistent {
                        let content = if app.command_history.is_empty() {
                            "(no prompt history)\n".to_string()
                        } else {
                            app.command_history.iter().enumerate()
                                .map(|(i, cmd)| format!("{}: {}", i, cmd))
                                .collect::<Vec<_>>().join("\n")
                        };
                        let lines: Vec<&str> = content.lines().collect();
                        let width = lines.iter().map(|l| l.len()).max().unwrap_or(40).max(20) as u16 + 4;
                        let height = (lines.len() as u16 + 2).max(5);
                        app.mode = Mode::PopupMode {
                            look: crate::popup::PopupLook::titled("show-prompt-history"),
                            command: "show-prompt-history".to_string(),
                            output: content,
                            process: None,
                            width: width.min(120),
                            height: height.min(40),
                            close: Default::default(),
                            popup_pane: None,
                            scroll_offset: 0,
                        };
                        state_dirty = true;
                    }
                }
                // copied from server/mod.rs run_server (line 7378 at 86a78100)
                CtrlReq::SwitchClient(target, flag, resp_tx) => {
                    // Resolve the target session name based on the flag
                    let current = app.port_file_base();
                    // This server's own `-L` namespace, as tmux's switch-client
                    // only ever sees the sessions of the server it runs on. The
                    // unscoped listing held only default namespace bases, so
                    // under -L `-l` never found the (namespaced) last session
                    // and `-n`/`-p`, finding no current session in the list,
                    // moved the client into the DEFAULT namespace's first one.
                    let all_sessions = crate::session::list_session_names_ns(app.socket_name.as_deref());
                    // Last session, taken from THIS client's own history
                    // (issue #566): never the data-dir-global `last_session`
                    // file, which every attach overwrites with the session
                    // being entered. No recorded previous session is "no last
                    // session", as tmux reports for a client that has not moved.
                    let last = app.latest_client_id
                        .and_then(|cid| app.client_registry.get(&cid))
                        .and_then(|info| info.last_session.clone());
                    let resolved = crate::session::resolve_switch_client(
                        flag,
                        &target,
                        &current,
                        &all_sessions,
                        last.as_deref(),
                        app.socket_name.as_deref(),
                    );
                    // #566: every branch now reports its outcome on the optional
                    // channel as well as on the TUI status line, because a
                    // one-shot CLI caller never sees a status line and so could
                    // not tell a completed switch from a silent no-op.
                    let mut reply = "OK".to_string();
                    match resolved {
                        Some(ref sess) if sess != &current => {
                            // Signal the attached client to switch by sending a directive
                            if let Some(cid) = app.latest_client_id {
                                crate::types::send_directive_to_client(cid, &format!("SWITCH {}", sess));
                            } else {
                                // No specific client ID, send to all attached clients
                                // shared: this session's clients, not every client of the process.
                                for c in lp.clients.iter() {
                                    crate::types::send_directive_to_client(*c, &format!("SWITCH {}", sess));
                                }
                            }
                        }
                        Some(_) => {
                            // Target is the same as current session
                            app.status_message = Some(("switch-client: already on that session".to_string(), std::time::Instant::now(), None));
                            state_dirty = true;
                        }
                        None => {
                            let msg = if flag == 't' && !target.is_empty() {
                                format!("switch-client: session not found: {}", target)
                            } else if flag == 'l' {
                                "switch-client: no last session".to_string()
                            } else if all_sessions.len() <= 1 {
                                "switch-client: only one session available".to_string()
                            } else {
                                "switch-client: no target session".to_string()
                            };
                            reply = format!("ERROR {}", msg);
                            app.status_message = Some((msg, std::time::Instant::now(), None));
                            state_dirty = true;
                        }
                    }
                    if let Some(rtx) = resp_tx {
                        let _ = rtx.send(reply);
                    }
                }
                // copied from server/mod.rs run_server (line 7443 at 86a78100)
                CtrlReq::SwitchClientTarget(raw, resp_tx) => {
                    // #483: `switch-client -t <target>` with a full
                    // session:window.pane / @window / %pane spec. Switch the
                    // client's session AND select the addressed window/pane, and
                    // validate the target exists so the CLI can exit non-zero.
                    let now = std::time::Instant::now();
                    let current = app.port_file_base();
                    // Resolve inside this server's own `-L` namespace. The
                    // unscoped listing skips every namespaced base, so on a
                    // `-L` socket it came back empty and any `-t <session>`
                    // failed with "can't find session" even though the target
                    // was right there in `list-sessions`. Registry bases carry
                    // the `<ns>__` prefix while the user types the bare name,
                    // so the request is qualified before it is matched.
                    let nav_ns = crate::session::session_namespace(&current).map(|s| s.to_string());
                    let all_sessions = crate::session::list_session_names_ns(nav_ns.as_deref());
                    let qualify = |name: &str| match nav_ns.as_deref() {
                        Some(ns) => format!("{}__{}", ns, name),
                        None => name.to_string(),
                    };
                    let pt = crate::cli::parse_target(&raw);
                    let sess_req = pt.session.clone().filter(|s| !s.is_empty());

                    // Resolve destination session: explicit prefix, else current.
                    let target_session = match &sess_req {
                        Some(s) => {
                            let q = qualify(s);
                            if all_sessions.contains(&q) {
                                Some(q)
                            } else {
                                all_sessions.iter().find(|x| x.starts_with(&q)).cloned()
                            }
                        }
                        None => Some(current.clone()),
                    };

                    let outcome: Result<bool, String> = match target_session {
                        None => Err(format!("can't find session: {}", sess_req.clone().unwrap_or_default())),
                        Some(dest) => {
                            let same_session = dest == current;
                            if !same_session {
                                // Cross-session (#483): if the target also names
                                // a window/pane, pre-select it on the DESTINATION
                                // server (one server per session) so the client
                                // lands there after it re-attaches, then signal
                                // the client to re-attach to dest.
                                //
                                // #555: the window/pane component is resolved on
                                // the destination BEFORE anything is signalled.
                                // The old shape forwarded the pre-select
                                // fire-and-forget (FocusWindow silently no-ops on
                                // a miss) and emitted SWITCH unconditionally, so
                                // an unresolvable cross-session component exited
                                // 0 and switched anyway, while the identical
                                // same-session target correctly errored: a
                                // driver's exit code was right exactly half the
                                // time. resolve_session also replaces the
                                // hand-rolled port-file/key reads.
                                // shared (#798 step 2): the destination is a
                                // session of this same server, served by this
                                // very loop, so the per session route (a TCP
                                // check and pre-select on the destination's
                                // listener) would wait on itself. A session
                                // target switches the client; a window or pane
                                // in another session is deferred to step 3.
                                if pt.window.is_some() || pt.window_name.is_some() || pt.pane.is_some() {
                                    Err("switch-client: a window or pane of another session is not supported by the shared server yet (step 2 of #798)".to_string())
                                } else {
                                    if let Some(cid) = app.latest_client_id {
                                        crate::types::send_directive_to_client(cid, &format!("SWITCH {}", dest));
                                    } else {
                                        for c in lp.clients.iter() {
                                            crate::types::send_directive_to_client(*c, &format!("SWITCH {}", dest));
                                        }
                                    }
                                    Ok(false)
                                }
                            } else {
                            // Same-session window/pane selection acts on THIS
                            // server directly.
                                if let Some(pid) = pt.pane {
                                    if pt.pane_is_id {
                                        if crate::tree::find_pane_by_id_global(&app, pid).is_some() {
                                            switch_with_copy_save(&mut app, |app| { crate::tree::focus_pane_by_id(app, pid); });
                                            unzoom_if_zoomed(&mut app);
                                            resize_all_panes(&mut app);
                                            Ok(true)
                                        } else {
                                            Err(format!("can't find pane: %{}", pid))
                                        }
                                    } else {
                                        // tmux (cmd-switch-client.c:140-151):
                                        // window_set_active_pane on the TARGET
                                        // window, then session_set_current to
                                        // it. focus_pane_by_index works on the
                                        // active window, so a `s:1.1` sent from
                                        // window 0 used to pick pane 1 of window
                                        // 0 and never move (test_issue483
                                        // case 3: srcWin=0 srcPane=0). Resolve
                                        // the window part first.
                                        let target_win = if let Some(w) = pt.window {
                                            if pt.window_is_id {
                                                app.windows.iter().position(|x| x.id == w)
                                            } else {
                                                app.win_pos(w)
                                            }
                                        } else if let Some(ref wname) = pt.window_name {
                                            app.windows.iter().position(|x| x.name == *wname)
                                        } else {
                                            Some(app.active_idx)
                                        };
                                        match target_win {
                                            Some(i) => {
                                                switch_with_copy_save(&mut app, |app| {
                                                    if i != app.active_idx {
                                                        app.last_window_idx = app.active_idx;
                                                        app.active_idx = i;
                                                    }
                                                    if let Some(pos) = pid.checked_sub(app.pane_base_index_of(i)) {
                                                        crate::tree::focus_pane_by_index(app, pos);
                                                    }
                                                });
                                                if let Some(win) = app.windows.get_mut(i) {
                                                    win.activity_flag = false; win.bell_flag = false; win.silence_flag = false;
                                                }
                                                unzoom_if_zoomed(&mut app);
                                                resize_all_panes(&mut app);
                                                Ok(true)
                                            }
                                            None => Err(format!("can't find window: {}", raw)),
                                        }
                                    }
                                } else if let Some(w) = pt.window {
                                    let internal = if pt.window_is_id {
                                        app.windows.iter().position(|x| x.id == w)
                                    } else {
                                        app.win_pos(w)
                                    };
                                    match internal {
                                        Some(i) => {
                                            if i != app.active_idx {
                                                switch_with_copy_save(&mut app, |app| {
                                                    app.last_window_idx = app.active_idx;
                                                    app.active_idx = i;
                                                });
                                                if let Some(win) = app.windows.get_mut(i) {
                                                    win.activity_flag = false; win.bell_flag = false; win.silence_flag = false;
                                                }
                                                resize_all_panes(&mut app);
                                            }
                                            Ok(true)
                                        }
                                        None => Err(format!("can't find window: {}", raw)),
                                    }
                                } else if let Some(ref wname) = pt.window_name {
                                    match app.windows.iter().position(|x| x.name == *wname) {
                                        Some(i) => {
                                            if i != app.active_idx {
                                                switch_with_copy_save(&mut app, |app| {
                                                    app.last_window_idx = app.active_idx;
                                                    app.active_idx = i;
                                                });
                                                resize_all_panes(&mut app);
                                            }
                                            Ok(true)
                                        }
                                        None => Err(format!("can't find window: {}", wname)),
                                    }
                                } else {
                                    // Session-only target equal to the current session: no-op.
                                    Ok(false)
                                }
                            }
                        }
                    };

                    match outcome {
                        Ok(selected) => {
                            meta_dirty = true;
                            state_dirty = true;
                            if selected { hook_event = Some("after-select-window"); }
                            let _ = resp_tx.send("OK".to_string());
                        }
                        Err(msg) => {
                            app.status_message = Some((helpers::status_line_error(&msg), now, None));
                            state_dirty = true;
                            let _ = resp_tx.send(format!("ERROR {}", msg));
                        }
                    }
                }
                // copied from server/mod.rs run_server (line 7641 at 86a78100)
                CtrlReq::SwitchClientTable(table, resp_tx) => {
                    // tmux `cmd_switch_client_exec`: `key_bindings_get_table(name, 0)`
                    // does NOT create the table, so naming one that has no
                    // bindings is an error, not a silent latch (issue #640).
                    // "root" and "prefix" always exist in tmux, and "root" is
                    // the default table the client falls back to.
                    match crate::server::helpers::resolve_switch_client_table(&app, &table) {
                        Ok(resolved) => {
                            app.current_key_table = resolved;
                            if let Some(rt) = resp_tx { let _ = rt.send("OK".to_string()); }
                        }
                        Err(msg) => {
                            app.status_message = Some((msg.clone(), std::time::Instant::now(), None));
                            if let Some(rt) = resp_tx { let _ = rt.send(format!("ERROR {}", msg)); }
                        }
                    }
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (line 3563 at 86a78100)
                CtrlReq::SelectPaneTarget { win, win_is_id, ref win_name, pane, pane_is_id, fire_hook } => {
                    let before = active_pane_identity(&app);
                    let internal_idx = if let Some(w) = win {
                        if win_is_id {
                            app.windows.iter().position(|x| x.id == w)
                        } else {
                            app.win_pos(w)
                        }
                    } else if let Some(name) = win_name.as_deref() {
                        app.windows.iter().position(|x| x.name == name)
                    } else {
                        None
                    };
                    // tmux's cmd-select-pane.c sets the active pane INSIDE the
                    // target window (`window_set_active_pane(w, wp, 1)`, :274,
                    // where `w` is `target->wl->window`) and never calls
                    // `session_select`, so the session's current window does
                    // not move. psmux used to focus the window first, which is
                    // why `select-pane -t s:1.0` switched the user's window
                    // (issue #693 item 3).
                    //
                    // A bare `%id` names its own window (CMD_FIND_PANE), so it
                    // reaches another window the same way an explicit
                    // `sess:N.M` does and must leave the current window alone
                    // just as much.
                    let target_window = match internal_idx {
                        Some(i) => Some(i),
                        None => match (pane, pane_is_id) {
                            (Some(p), true) => crate::tree::find_window_pos_of_pane_id(&app, p),
                            _ => None,
                        },
                    };
                    let other_window = target_window.filter(|i| *i != app.active_idx);
                    if let Some(i) = other_window {
                        let moved = match (pane, pane_is_id) {
                            (Some(p), true) => crate::tree::set_window_active_pane_by_id(&mut app, i, p),
                            (Some(p), false) => p.checked_sub(app.pane_base_index_of(i))
                                .is_some_and(|pos| crate::tree::set_window_active_pane_by_index(&mut app, i, pos)),
                            // `select-pane -t <window>` with no pane part names
                            // that window's already active pane, so nothing
                            // moves anywhere (tmux: `wp == w->active`, :269).
                            (None, _) => false,
                        };
                        meta_dirty = true;
                        if moved {
                            // The active pane of ANOTHER window changed, which
                            // `active_pane_identity` (the current window's) can
                            // never see, so the hook is decided here.
                            note_pane_focus_change(&app, &mut notify_events);
                            if fire_hook {
                                hook_event = Some("after-select-pane");
                            }
                        }
                    } else {
                    if let Some(p) = pane {
                        let old_path = app.windows[app.active_idx].active_path.clone();
                        if pane_is_id {
                            switch_with_copy_save(&mut app, |app| { focus_pane_by_id(app, p); });
                            // A floating pane comes to the front (cmd-select-pane.c:282,
                            // window_redraw_active_switch).
                            crate::tree::raise_floating_by_id(&mut app, p);
                        } else if let Some(pos) = p.checked_sub(app.pane_base_index_of(app.active_idx)) {
                            switch_with_copy_save(&mut app, |app| { focus_pane_by_index(app, pos); });
                        }
                        if app.windows[app.active_idx].active_path != old_path {
                            // tmux pushes the pane we came from onto
                            // `w->last_panes` inside `window_set_active_pane(w,
                            // wp, 1)` (window.c), so a `-t` select IS what
                            // makes a later `select-pane -l` work.  psmux only
                            // recorded it for the directional forms, so two
                            // `-t` selects in a row left `-l` with nothing to
                            // go back to (#693 item 5).
                            app.last_pane_path = old_path;
                            unzoom_if_zoomed(&mut app);
                        }
                        let win = &mut app.windows[app.active_idx];
                        if let Some(pid) = crate::tree::get_active_pane_id(&win.root, &win.active_path) {
                            crate::tree::touch_mru(&mut win.pane_mru, pid);
                        }
                    }
                    meta_dirty = true;
                    // cmd-select-pane.c:269 returns before the hook when the
                    // target pane is already the active one.
                    if active_pane_identity(&app) != before {
                        note_pane_focus_change(&app, &mut notify_events);
                        if fire_hook {
                            hook_event = Some("after-select-pane");
                        }
                    }
                    }
                }
                // copied from server/mod.rs run_server (line 6780 at 86a78100)
                CtrlReq::SelectWindowSpec { ref spec, ref pane, relative, toggle, ref resp } => {
                    // Every symbolic and offset form goes through the same
                    // resolver move-window and swap-window have used since
                    // #602; select-window simply never called it (#693 item 4).
                    // -n/-p/-l keep the hooks of NextWindow, PrevWindow and
                    // LastWindow: before-select-window for the first two only.
                    // A target that names nothing runs no hook at all: tmux
                    // resolves the target before the command runs, so a miss
                    // never reaches it. The target is resolved again after
                    // the hook, which may have moved or killed windows.
                    let resolved = match temp_target::select_window_target_pos(&app, spec, pane.as_deref()) {
                        Err(msg) => Err(msg),
                        Ok(_) => {
                            if relative != Some(crate::types::RelativeWindow::Last) {
                                if let Some(cmds) = app.hooks.get("before-select-window") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                            }
                            temp_target::select_window_target_pos(&app, spec, pane.as_deref())
                        }
                    };
                    match resolved {
                        Ok(pos) => match relative {
                            // `-T` on the current window selects the last
                            // one; with none it is an error and no after
                            // hook runs (cmd-select-window.c:131-138).
                            None => match temp_target::select_window_destination(&app, pos, toggle) {
                                Ok(dest) => {
                                    focus_window_at(&mut app, dest);
                                    meta_dirty = true;
                                    hook_event = Some("after-select-window");
                                    let _ = resp.send(Ok(()));
                                }
                                Err(msg) => {
                                    app.status_message = Some((msg.clone(), std::time::Instant::now(), None));
                                    state_dirty = true;
                                    let _ = resp.send(Err(msg));
                                }
                            },
                            // The target was only checked; the move is the
                            // one NextWindow and PrevWindow make.
                            Some(crate::types::RelativeWindow::Next) => {
                                if !app.windows.is_empty() { switch_with_copy_save(&mut app, |app| { app.last_window_idx = app.active_idx; app.active_idx = (app.active_idx + 1) % app.windows.len(); }); resize_all_panes(&mut app); } meta_dirty = true; hook_event = Some("after-select-window");
                                let _ = resp.send(Ok(()));
                            }
                            Some(crate::types::RelativeWindow::Prev) => {
                                if !app.windows.is_empty() { switch_with_copy_save(&mut app, |app| { app.last_window_idx = app.active_idx; app.active_idx = (app.active_idx + app.windows.len() - 1) % app.windows.len(); }); resize_all_panes(&mut app); } meta_dirty = true; hook_event = Some("after-select-window");
                                let _ = resp.send(Ok(()));
                            }
                            // And the one LastWindow makes, with its error.
                            Some(crate::types::RelativeWindow::Last) => match app.last_window_pos() {
                                Some(last) => {
                                    switch_with_copy_save(&mut app, |app| {
                                        let tmp = app.active_idx;
                                        app.active_idx = last;
                                        app.last_window_idx = tmp;
                                    });
                                    meta_dirty = true;
                                    hook_event = Some("after-select-window");
                                    let _ = resp.send(Ok(()));
                                }
                                None => { let _ = resp.send(Err("no last window".to_string())); }
                            },
                        },
                        Err(msg) => {
                            app.status_message = Some((format!("select-window: {}", msg), std::time::Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                    }
                }
                // copied from server/mod.rs run_server (line 4478 at 86a78100)
                CtrlReq::SetPaneAttrs { title, style } => {
                    // select-pane -T/-P (#592): runs under a temporary -t
                    // focus, so "active pane" here is the target. Both
                    // attributes apply in this single request; the temp
                    // focus restores right after it.
                    app.pane_style_local |= style.is_some();
                    let win = &mut app.windows[app.active_idx];
                    if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                        if let Some(t) = title {
                            p.title_locked = !t.is_empty();
                            p.title = t;
                        }
                        if let Some(s) = style {
                            crate::pane_style::select_pane_style(p, &s);
                        }
                    }
                    meta_dirty = true;
                }
                // copied from server/mod.rs run_server (line 4370 at 86a78100)
                CtrlReq::SendMouse(cid) => { if app.mouse_enabled { app.latest_client_id = Some(cid); crate::window_ops::send_mouse_event(&mut app); state_dirty = true; meta_dirty = true; } }
                // copied from server/mod.rs run_server (line 6132 at 86a78100)
                CtrlReq::SetWindowSize(value) => {
                    match crate::resize_window::set_active_window_size_mode(&mut app, value) {
                        Ok(()) => {
                            meta_dirty = true;
                            state_dirty = true;
                        }
                        Err(error) => {
                            app.status_message = Some((error, Instant::now(), None));
                        }
                    }
                }
                // shared: server-info, info and show-messages from an attached
                // client, the text run_server sends
                CtrlReq::ServerInfo(resp) => {
                    let _ = resp.send(crate::commands::server_info_text(&app));
                }
                // copied from server/mod.rs run_server (line 8279 at 86a78100)
                // the same as server/mod.rs run_server: a failed command's
                // error goes to the status line.
                CtrlReq::ShowTextPopup(_, content) if helpers::popup_prompt_error(&content).is_some() => {
                    if let Some(message) = helpers::popup_prompt_error(&content) {
                        app.status_message = Some((message, std::time::Instant::now(), None));
                        state_dirty = true;
                    }
                }
                CtrlReq::ShowTextPopup(title, content) => {
                    let lines: Vec<&str> = content.lines().collect();
                    let width = lines.iter().map(|l| l.len()).max().unwrap_or(40).max(20) as u16 + 4;
                    let height = (lines.len() as u16 + 2).max(5);
                    app.mode = Mode::PopupMode {
                        look: crate::popup::PopupLook::titled(&title),
                        command: title,
                        output: content,
                        process: None,
                        width: width.min(120),
                        height,
                        close: Default::default(),
                        popup_pane: None,
                        scroll_offset: 0,
                    };
                    state_dirty = true;
                }
                // the same as server/mod.rs run_server
                CtrlReq::OpenChooser(kind, template, format, expand) => {
                    crate::commands::open_client_chooser(&app, kind, template.as_deref(), format.as_deref(), expand);
                }
                // copied from server/mod.rs run_server (line 4340 at 86a78100)
                CtrlReq::MouseDown(cid,x,y) => { if app.mouse_enabled { let previous = crate::program_status::focused_identity(&app); app.latest_client_id = Some(cid); remote_mouse_down(&mut app, x, y); if crate::program_status::focused_identity(&app) != previous { crate::program_status::acknowledge_focused(&app); } state_dirty = true; meta_dirty = true; echo_pending_until = Some(Instant::now()); } }
                // copied from server/mod.rs run_server (line 4341 at 86a78100)
                CtrlReq::MouseDownRight(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_mouse_button(&mut app, x, y, 2, true); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                // copied from server/mod.rs run_server (line 4342 at 86a78100)
                CtrlReq::MouseDownMiddle(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_mouse_button(&mut app, x, y, 1, true); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                // copied from server/mod.rs run_server (line 4343 at 86a78100)
                CtrlReq::MouseDrag(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_mouse_drag(&mut app, x, y); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                // copied from server/mod.rs run_server (line 4344 at 86a78100)
                CtrlReq::MouseUp(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_mouse_up(&mut app, x, y); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                // copied from server/mod.rs run_server (line 4345 at 86a78100)
                CtrlReq::MouseUpRight(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_mouse_button(&mut app, x, y, 2, false); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                // copied from server/mod.rs run_server (line 4346 at 86a78100)
                CtrlReq::MouseUpMiddle(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_mouse_button(&mut app, x, y, 1, false); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                // #604: a bare pointer move only earns a redraw if it actually
                // reached a pane.  Nothing the server renders depends on the
                // pointer position (border hover highlighting is drawn by the
                // client from its own pointer state), so marking the whole
                // state dirty here pushed a full frame and repainted the entire
                // screen for every pointer sample.  This is the same rule as
                // the PaneMouse arm below, for pointer samples that land
                // outside every pane.
                // copied from server/mod.rs run_server (line 4355 at 86a78100)
                CtrlReq::MouseMove(cid,x,y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); if remote_mouse_motion(&mut app, x, y) { state_dirty = true; echo_pending_until = Some(Instant::now()); } } }
                // copied from server/mod.rs run_server (line 4368 at 86a78100)
                CtrlReq::MouseKey(cid, name, target, col, row, btn) => { if app.mouse_enabled { app.latest_client_id = Some(cid); crate::window_ops::handle_mouse_key(&mut app, &name, &target, col, row, btn); state_dirty = true; meta_dirty = true; } }
                CtrlReq::StatusMouse(cid, ev) => { if app.mouse_enabled { app.latest_client_id = Some(cid); crate::window_ops::handle_status_mouse(&mut app, &ev); state_dirty = true; meta_dirty = true; } }
                // copied from server/mod.rs run_server (line 4369 at 86a78100)
                CtrlReq::MouseForward(cid, pane_id, btn, col, row, press) => { if app.mouse_enabled { app.latest_client_id = Some(cid); crate::window_ops::forward_mouse_to_pane(&mut app, pane_id, btn, press, Some((col, row))); state_dirty = true; } }
                // copied from server/mod.rs run_server (line 4356 at 86a78100)
                CtrlReq::ScrollUp(cid, x, y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_scroll_up(&mut app, x, y); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                // copied from server/mod.rs run_server (line 4357 at 86a78100)
                CtrlReq::ScrollDown(cid, x, y) => { if app.mouse_enabled { app.latest_client_id = Some(cid); remote_scroll_down(&mut app, x, y); state_dirty = true; echo_pending_until = Some(Instant::now()); } }
                // #604: `pane-mouse <id> 35 ...` is a bare pointer move.  When
                // the pane never asked for any-event tracking it changes
                // nothing, so it must not push a frame and repaint the client.
                // Measured on this tree with PSMUX_CLIENT_DEBUG=1: sweeping the
                // pointer 60 times across a pane running nvim drove 24 full
                // client redraws, against 0 while idle.  With this gate and the
                // client-side one in client.rs it is 1, the same as idle.
                // copied from server/mod.rs run_server (line 4365 at 86a78100)
                CtrlReq::PaneMouse(cid, pane_id, button, col, row, press, replay) => { if app.mouse_enabled { app.latest_client_id = Some(cid); let inert = crate::window_ops::pane_mouse_is_inert_motion(&app, pane_id, button); let clock_closed = crate::window_ops::handle_client_pane_mouse(&mut app, pane_id, button, col, row, press, replay); hook_event = if clock_closed { Some("pane-mode-changed") } else { hook_event }; if !inert { state_dirty = true; meta_dirty = true; echo_pending_until = Some(Instant::now()); } } }
                // copied from server/mod.rs run_server (line 4371 at 86a78100)
                CtrlReq::PaneScroll(cid, pane_id, up, at, mods) => { if app.mouse_enabled { app.latest_client_id = Some(cid); let clock_closed = crate::window_ops::handle_pane_wheel(&mut app, pane_id, up, at, mods); hook_event = if clock_closed { Some("pane-mode-changed") } else { hook_event }; state_dirty = true; meta_dirty = true; echo_pending_until = Some(Instant::now()); } }
                CtrlReq::PaneHWheel(cid, pane_id, right, at, mods) => { if app.mouse_enabled { app.latest_client_id = Some(cid); let clock_closed = crate::window_ops::handle_pane_hwheel(&mut app, pane_id, right, at, mods); hook_event = if clock_closed { Some("pane-mode-changed") } else { hook_event }; state_dirty = true; meta_dirty = true; } }
                // copied from server/mod.rs run_server (line 4247 at 86a78100)
                CtrlReq::CopyEnter => { enter_copy_mode(&mut app); hook_event = Some("pane-mode-changed"); }
                // copied from server/mod.rs run_server (line 4248 at 86a78100)
                CtrlReq::CopyModeCmd(flags) => {
                    match crate::copy_mode::run_copy_mode_command(&mut app, flags) {
                        crate::copy_mode::CopyModeOutcome::ModeChanged => {
                            state_dirty = true;
                            hook_event = Some("pane-mode-changed");
                        }
                        crate::copy_mode::CopyModeOutcome::Nothing => {}
                        crate::copy_mode::CopyModeOutcome::ForwardPageUp => {
                            // scroll-enter-copy-mode is off: forward PageUp to the
                            // active pane so apps like less/vim/WSL receive it (#284).
                            send_text_to_active(&mut app, "\x1b[5~")?;
                            echo_pending_until = Some(Instant::now());
                        }
                    }
                }
                // copied from server/mod.rs run_server (line 7672 at 86a78100)
                CtrlReq::CopyModePageUp => {
                    // Same motion as `copy-mode -u`: enter copy mode and scroll
                    // up one page.  This used to move the cursor 20 rows, which
                    // is neither a page nor anything tmux does.
                    enter_copy_mode(&mut app);
                    crate::copy_mode::page_scroll(&mut app, true, false);
                }
                // copied from server/mod.rs run_server (line 4264 at 86a78100)
                CtrlReq::CopyMove(dx, dy) => { move_copy_cursor(&mut app, dx, dy); }
                // copied from server/mod.rs run_server (line 4265 at 86a78100)
                CtrlReq::CopyAnchor => { if let Some((r,c)) = current_prompt_pos(&mut app) { app.copy_anchor = Some((r,c)); app.copy_anchor_scroll_offset = app.copy_scroll_offset; app.copy_pos = Some((r,c)); } }
                // copied from server/mod.rs run_server (line 4266 at 86a78100)
                CtrlReq::CopyYank => {
                    let _ = yank_selection(&mut app);
                    if let Some(cmds) = app.hooks.get("pane-set-clipboard") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    exit_copy_mode(&mut app);
                    hook_event = Some("pane-mode-changed");
                }
                // copied from server/mod.rs run_server (line 4272 at 86a78100)
                CtrlReq::CopyRectToggle => {
                    crate::copy_mode::toggle_rectangle(&mut app);
                }
                // copied from server/mod.rs run_server (line 4366 at 86a78100)
                CtrlReq::CopyDragBegin(cid, pane_id, a_col, a_row, c_col, c_row, rect_sel) => { if app.mouse_enabled { app.latest_client_id = Some(cid); copy_drag_begin(&mut app, pane_id, a_col, a_row, c_col, c_row, rect_sel); state_dirty = true; meta_dirty = true; echo_pending_until = Some(Instant::now()); } }
                // copied from server/mod.rs run_server (line 4263 at 86a78100)
                CtrlReq::ClockMode => { app.mode = Mode::ClockMode; state_dirty = true; hook_event = Some("pane-mode-changed"); }
                // copied from server/mod.rs run_server (line 4367 at 86a78100)
                CtrlReq::StatusWheel(cid, up, mods) => { if app.mouse_enabled { app.latest_client_id = Some(cid); crate::window_ops::handle_status_wheel(&mut app, up, mods); state_dirty = true; meta_dirty = true; } }
                // copied from server/mod.rs run_server (line 8072 at 86a78100)
                CtrlReq::FocusIn => {
                    if app.focus_events {
                        // Forward focus-in escape sequence to all panes in active window
                        let win = &mut app.windows[app.active_idx];
                        fn send_focus_seq(node: &mut Node, seq: &[u8]) {
                            match node {
                                Node::Leaf(p) => { let _ = p.writer.write_all(seq); let _ = p.writer.flush(); }
                                Node::Split { children, .. } => { for c in children { send_focus_seq(c, seq); } }
                            }
                        }
                        send_focus_seq(&mut win.root, b"\x1b[I");
                    }
                    hook_event = Some("pane-focus-in");
                }
                // copied from server/mod.rs run_server (line 8086 at 86a78100)
                CtrlReq::FocusOut => {
                    if app.focus_events {
                        let win = &mut app.windows[app.active_idx];
                        fn send_focus_seq(node: &mut Node, seq: &[u8]) {
                            match node {
                                Node::Leaf(p) => { let _ = p.writer.write_all(seq); let _ = p.writer.flush(); }
                                Node::Split { children, .. } => { for c in children { send_focus_seq(c, seq); } }
                            }
                        }
                        send_focus_seq(&mut win.root, b"\x1b[O");
                    }
                    hook_event = Some("pane-focus-out");
                }
                // copied from server/mod.rs run_server (line 7162 at 86a78100)
                CtrlReq::SetClientFocus(cid, focused) => {
                    if let Some(info) = app.client_registry.get_mut(&cid) {
                        info.focused = focused;
                    }
                }
                // copied from server/mod.rs run_server (line 8099 at 86a78100)
                CtrlReq::CommandPrompt(args, wait, resp) => {
                    // Opened on an attached client, which gets it in its next
                    // state frame (#789 follow up). It used to open a prompt in
                    // the server that no client drew, with only -I kept.
                    match helpers::request_client_prompt(&mut app, &args) {
                        Ok(helpers::PromptRequestOutcome::Queued(id)) => {
                            if wait {
                                app.prompt_waiters.push((id, resp));
                            } else {
                                let _ = resp.send(String::new());
                            }
                            state_dirty = true;
                        }
                        Ok(helpers::PromptRequestOutcome::Ignored) => { let _ = resp.send(String::new()); }
                        Err(e) => { let _ = resp.send(format!("ERROR: {}", e)); }
                    }
                }
                // copied from server/mod.rs run_server (line 8116 at 86a78100)
                CtrlReq::PromptDone(id) => {
                    app.finish_prompt_request(id);
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (line 8221 at 86a78100)
                CtrlReq::OverlayClose => {
                    match app.mode {
                        Mode::PopupMode { .. } | Mode::MenuMode { .. } | Mode::ConfirmMode { .. } | Mode::PaneChooser { .. } | Mode::ClockMode | Mode::CustomizeMode { .. } => {
                            app.mode = Mode::Passthrough;
                            state_dirty = true;
                        }
                        _ => {}
                    }
                }
                // copied from server/mod.rs run_server (line 8665 at d112df9e).
                // r27 (#767 in shared mode): new-pane was refused, so a float
                // never existed on a shared server. The pane id comes from
                // app.next_pane_id, which holds the server wide counter for the
                // span of this request (`ids::ServerIds::lend`).
                CtrlReq::NewFloat { command, x, y, w, h, border, title, start_dir, detached, empty, resp, extra } => {
                    let win_w = app.last_window_area.width.max(10);
                    let win_h = app.last_window_area.height.max(10);
                    let (dw, dh) = crate::floating::default_size(win_w, win_h);
                    let fw = w.unwrap_or(dw).min(win_w).max(3);
                    let fh = h.unwrap_or(dh).min(win_h).max(3);
                    let (fx, fy) = if x.is_some() || y.is_some() {
                        crate::floating::clamp_into(x.unwrap_or(0), y.unwrap_or(0), fw, fh, win_w, win_h)
                    } else {
                        crate::floating::resolve_position("centre", win_w, win_h, fw, fh)
                    };
                    let sd = start_dir.map(|d| expand_format(&d, &app)).filter(|d| !d.is_empty());
                    let inner_h = fh.saturating_sub(2).max(1);
                    let inner_w = fw.saturating_sub(2).max(1);
                    let pane_id = app.next_pane_id;
                    let pane_opt = if empty {
                        crate::popup::create_empty_pane(inner_h, inner_w, pane_id)
                    } else {
                        crate::popup::create_popup_pane(
                            &command,
                            sd.as_deref(),
                            inner_h,
                            inner_w,
                            pane_id,
                            &app.session_name,
                            &{
                                let mut env = app.environment.clone();
                                for (k, v) in &extra.env { env.insert(k.clone(), v.clone()); }
                                env
                            },
                            &app.env_scopes.child_removals(&app.environment),
                            app.host_colors.as_ref(),
                            &crate::format::expand_format(&app.default_shell, &app),
                        )
                    };
                    if let Some(mut pane) = pane_opt {
                        app.next_pane_id += 1;
                        let title_str = title.clone().unwrap_or_default();
                        if !title_str.is_empty() {
                            pane.title = title_str.clone();
                            pane.title_locked = true;
                        }
                        let border_style = if border.is_empty() { "single".to_string() } else { border.clone() };
                        let fp = crate::types::FloatingPane {
                            pane,
                            x: fx, y: fy, w: fw, h: fh,
                            border: border_style,
                            id: pane_id,
                            title: title_str,
                            position: None,
                            styles: extra.styles.clone(),
                        };
                        let win = &mut app.windows[app.active_idx];
                        win.floating.push(fp);
                        if !detached {
                            win.floating_focus = Some(win.floating.len() - 1);
                        }
                        state_dirty = true;
                        if let Some(r) = resp { let _ = r.send(format!("%{}", pane_id)); }
                    } else {
                        app.status_message = Some(("new-pane: failed to start pane".to_string(), Instant::now(), None));
                        if let Some(r) = resp { let _ = r.send(String::new()); }
                    }
                }
                // copied from server/mod.rs run_server (line 8168 at d553d6c8)
                CtrlReq::ConfirmBefore(spec, cmd, resp) => {
                    let reply = match helpers::open_confirm_prompt(&mut app, &spec, cmd) {
                        Ok(()) => { state_dirty = true; String::new() }
                        Err(e) => format!("ERROR: {}", e),
                    };
                    if let Some(r) = resp { let _ = r.send(reply); }
                }
                // shared (r27-shC): psmux's run-command, a line run through the
                // path a binding and the prompt take (execute_command_string),
                // as run_server's arm (server/mod.rs RunCommand at d112df9e)
                // does. It was refused, so `run-command new-session -d -s x`
                // made nothing (test_issue200_new_session, test_issue200_proof)
                // and kill-session -C, which the protocol handler sends as one,
                // got no answer. A command the shared server does not run is
                // refused as a menu item naming it is; new-session is served
                // here, by execute_command_string's shared start
                // (queue_loop_start). Its server wide writes reach every
                // session, as a line's do.
                // copied from server/mod.rs run_server (CtrlReq::DecideOtherSession
                // at 81b83b40). A one shot `show-options -t B` (and list-windows,
                // show-environment, set-environment, lock-session) on A's
                // listener whose bare `-t` the listener does not route: the
                // connection relays it to B's listener from its own thread. With
                // no arm it read B's options from A.
                CtrlReq::DecideOtherSession(line, resp) => {
                    let words = crate::commands::parse_command_line(&line);
                    let parts: Vec<&str> = words.iter().map(String::as_str).collect();
                    let decision = if parts.is_empty() {
                        crate::commands::OtherSessionDecision::Local
                    } else {
                        crate::commands::decide_other_session(&app, &parts, &line)
                    };
                    let reply = match decision {
                        crate::commands::OtherSessionDecision::Local => Ok(None),
                        crate::commands::OtherSessionDecision::Other { port, key, line, .. } => Ok(Some((port, key, line))),
                        crate::commands::OtherSessionDecision::Refused(msg) => {
                            app.status_message = Some((msg.clone(), Instant::now(), None));
                            state_dirty = true;
                            Err(msg)
                        }
                    };
                    let _ = resp.send(reply);
                }
                // As run_server's arm (server/mod.rs CtrlReq::ForwardToOtherSession):
                // an attached client's `set -t B:` runs in B (#1014 case 3).
                CtrlReq::ForwardToOtherSession(line, resp) => {
                    let reply = super::server::forward_line_to_sibling(&app, &line);
                    if let Err(ref msg) = reply {
                        app.status_message = Some((msg.clone(), Instant::now(), None));
                    }
                    if reply != Ok(false) {
                        state_dirty = true;
                    }
                    let _ = resp.send(reply);
                }
                CtrlReq::RunCommand(cmd, resp) => {
                    let aliases = crate::command_alias::read(&lp.aliases);
                    let refused = super::router::first_unsupported_aliased(&cmd, |n| aliases.get(n))
                        .filter(|name| !matches!(crate::cli::full_command_name(name).unwrap_or(name.as_str()), "new-session"));
                    let reply = match refused {
                        Some(name) => format!("error: {}", super::refused::message(&name)),
                        None => {
                            let reply = match execute_command_string(&mut app, &cmd) {
                                Ok(()) => "OK".to_string(),
                                Err(e) => format!("error: {}", e),
                            };
                            let writes = super::router::global_writes(&cmd);
                            if !writes.is_empty() {
                                super::server::spread_writes_then(app.session_id, writes, || {});
                            }
                            reply
                        }
                    };
                    state_dirty = true;
                    let _ = resp.send(reply);
                }
                // copied from server/mod.rs run_server (line 8474 at d553d6c8)
                CtrlReq::ConfirmRespond(yes) => {
                    if let Mode::ConfirmMode { ref command, .. } = app.mode {
                        let cmd = command.clone();
                        app.mode = Mode::Passthrough;
                        if yes {
                            let _ = execute_command_string(&mut app, &cmd);
                        }
                        state_dirty = true;
                    }
                }
                // copied from server/mod.rs run_server (line 5647 at 86a78100)
                CtrlReq::ResizePane(dir, amount) => {
                    // A focused floating pane resizes itself (and its PTY) instead
                    // of the tiled layout.
                    let mut handled_float = false;
                    {
                        let win_w = app.last_window_area.width.max(10);
                        let win_h = app.last_window_area.height.max(10);
                        let win = &mut app.windows[app.active_idx];
                        if let Some(fi) = win.floating_focus {
                            if let Some(fp) = win.floating.get_mut(fi) {
                                let d = amount as i16;
                                match dir.as_str() {
                                    "L" => fp.w = (fp.w as i16 - d).max(3) as u16,
                                    "R" => fp.w = (fp.w as i16 + d).max(3) as u16,
                                    "U" => fp.h = (fp.h as i16 - d).max(3) as u16,
                                    "D" => fp.h = (fp.h as i16 + d).max(3) as u16,
                                    _ => {}
                                }
                                fp.w = fp.w.min(win_w);
                                fp.h = fp.h.min(win_h);
                                let (nx, ny) = crate::floating::clamp_into(fp.x, fp.y, fp.w, fp.h, win_w, win_h);
                                fp.x = nx; fp.y = ny;
                                let inner_h = fp.h.saturating_sub(2).max(1);
                                let inner_w = fp.w.saturating_sub(2).max(1);
                                if fp.pane.last_rows != inner_h || fp.pane.last_cols != inner_w {
                                    let _ = fp.pane.master.resize(portable_pty::PtySize { rows: inner_h, cols: inner_w, pixel_width: 0, pixel_height: 0 });
                                    if let Ok(mut parser) = fp.pane.term.lock() { parser.screen_mut().set_size(inner_h, inner_w); }
                                    fp.pane.last_rows = inner_h;
                                    fp.pane.last_cols = inner_w;
                                }
                                handled_float = true;
                            }
                        }
                    }
                    if handled_float {
                        state_dirty = true;
                    } else {
                        unzoom_if_zoomed(&mut app);
                        match dir.as_str() {
                            "U" | "D" => { resize_pane_vertical(&mut app, if dir == "U" { -(amount as i16) } else { amount as i16 }); }
                            "L" | "R" => { resize_pane_horizontal(&mut app, if dir == "L" { -(amount as i16) } else { amount as i16 }); }
                            _ => {}
                        }
                        resize_all_panes(&mut app); meta_dirty = true;
                        hook_event = Some("after-resize-pane");
                    }
                }
                // copied from server/mod.rs run_server (line 7931 at 86a78100)
                CtrlReq::ResizePaneAbsolute(axis, size) => {
                    // tmux: resize-pane -x/-y sets the focused float's absolute
                    // OUTER size (and its PTY) instead of the tiled pane.
                    let mut handled_float = false;
                    {
                        let win_w = app.last_window_area.width.max(10);
                        let win_h = app.last_window_area.height.max(10);
                        let win = &mut app.windows[app.active_idx];
                        if let Some(fi) = win.floating_focus {
                            if let Some(fp) = win.floating.get_mut(fi) {
                                match axis.as_str() {
                                    "x" => fp.w = size.max(3).min(win_w),
                                    "y" => fp.h = size.max(3).min(win_h),
                                    _ => {}
                                }
                                let (nx, ny) = crate::floating::clamp_into(fp.x, fp.y, fp.w, fp.h, win_w, win_h);
                                fp.x = nx; fp.y = ny;
                                let inner_h = fp.h.saturating_sub(2).max(1);
                                let inner_w = fp.w.saturating_sub(2).max(1);
                                if fp.pane.last_rows != inner_h || fp.pane.last_cols != inner_w {
                                    let _ = fp.pane.master.resize(portable_pty::PtySize { rows: inner_h, cols: inner_w, pixel_width: 0, pixel_height: 0 });
                                    if let Ok(mut parser) = fp.pane.term.lock() { parser.screen_mut().set_size(inner_h, inner_w); }
                                    fp.pane.last_rows = inner_h;
                                    fp.pane.last_cols = inner_w;
                                }
                                handled_float = true;
                            }
                        }
                    }
                    if handled_float {
                        state_dirty = true;
                    } else {
                        unzoom_if_zoomed(&mut app);
                        resize_pane_absolute(&mut app, &axis, size);
                        resize_all_panes(&mut app);
                        hook_event = Some("after-resize-pane");
                    }
                }
                // copied from server/mod.rs run_server (line 7969 at 86a78100)
                CtrlReq::ResizePanePercent(axis, pct) => {
                    unzoom_if_zoomed(&mut app);
                    // Convert percentage to absolute size based on current window dimensions
                    let area = app.last_window_area;
                    let total = if axis == "x" { area.width } else { area.height };
                    let abs_size = ((total as u32) * (pct as u32) / 100).max(1) as u16;
                    resize_pane_absolute(&mut app, &axis, abs_size);
                    resize_all_panes(&mut app);
                    hook_event = Some("after-resize-pane");
                }
                // copied from server/mod.rs run_server (line 8045 at 86a78100)
                CtrlReq::SendPrefix => {
                    // Send the prefix key to the active pane as if typed
                    // Nothing to send when the prefix is None (tmux cmd-send-keys.c).
                    let encoded: Vec<u8> = match app.prefix_key {
                        Some((crossterm::event::KeyCode::Char(c), m)) if m.contains(crossterm::event::KeyModifiers::CONTROL) => {
                            vec![(c.to_ascii_lowercase() as u8) & 0x1F]
                        }
                        Some((crossterm::event::KeyCode::Char(c), _)) => format!("{}", c).into_bytes(),
                        _ => vec![],
                    };
                    if !encoded.is_empty() {
                        let win = &mut app.windows[app.active_idx];
                        // send-prefix is a key (tmux window_pane_key), so an
                        // input-off pane does not get it.
                        if let Some(p) = active_pane_mut(&mut win.root, &win.active_path).filter(|p| p.accepts_input()) {
                            let _ = p.writer.write_all(&encoded);
                            let _ = p.writer.flush();
                        }
                    }
                }
                // copied from server/mod.rs run_server (line 5869 at 86a78100)
                CtrlReq::DisplayPanes => {
                    app.mode = Mode::PaneChooser { opened_at: std::time::Instant::now() };
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (line 5873 at 86a78100)
                CtrlReq::DisplayPaneSelect(digit) => {
                    let previous = crate::program_status::focused_identity(&app);
                    // User pressed a digit during display-panes overlay: select the matching pane
                    let win = &app.windows[app.active_idx];
                    let mut rects: Vec<(Vec<usize>, ratatui::layout::Rect)> = Vec::new();
                    crate::tree::compute_rects(&win.root, app.last_window_area, &mut rects);
                    for (i, (path, _)) in rects.iter().enumerate() {
                        if i >= 10 { break; }
                        let mapped = (i + app.pane_base_index_of(app.active_idx)) % 10;
                        if mapped == digit {
                            let new_path = path.clone();
                            let old_path = app.windows[app.active_idx].active_path.clone();
                            app.windows[app.active_idx].active_path = new_path;
                            if crate::program_status::focused_identity(&app) != previous {
                                crate::program_status::acknowledge_focused(&app);
                            }
                            if app.windows[app.active_idx].active_path != old_path {
                                app.last_pane_path = old_path;
                            }
                            break;
                        }
                    }
                    app.mode = Mode::Passthrough;
                    state_dirty = true;
                    meta_dirty = true;
                }
                // copied from server/mod.rs run_server (line 5694 at 86a78100)
                CtrlReq::SetBuffer(content) => {
                    app.paste_add(content);
                }
                // copied from server/mod.rs run_server (line 5950 at 5068b6fc)
                CtrlReq::ShowBuffer(resp) => {
                    let content = app.paste_top().unwrap_or_default().to_string();
                    let _ = resp.send(content);
                }
                // copied from server/mod.rs run_server (line 5954 at 5068b6fc)
                CtrlReq::ShowNamedBuffer(resp, name) => {
                    let _ = resp.send(app.paste_get(&name).map(str::to_string));
                }
                // copied from server/mod.rs run_server (lines 7346 to 7363 at f6611646)
                CtrlReq::SelectLayout(layout, reply) => {
                    unzoom_if_zoomed(&mut app);
                    let applied = apply_layout(&mut app, &layout);
                    if let Some(reply) = reply {
                        let _ = reply.send(applied.as_ref().err().cloned().unwrap_or_default());
                    }
                    resize_all_panes(&mut app);
                    meta_dirty = true;
                    state_dirty = true;
                    if applied.is_ok() { hook_event = Some("after-select-layout"); }
                }
                CtrlReq::NextLayout => {
                    unzoom_if_zoomed(&mut app);
                    cycle_layout(&mut app);
                    resize_all_panes(&mut app);
                    meta_dirty = true;
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (line 8308 at f6611646)
                CtrlReq::PrevLayout => {
                    unzoom_if_zoomed(&mut app);
                    cycle_layout_reverse(&mut app);
                    resize_all_panes(&mut app);
                    meta_dirty = true;
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (line 6119 at f6611646)
                CtrlReq::RotateWindow(upward) => {
                    rotate_panes(&mut app, upward);
                    meta_dirty = true;
                    hook_event = Some("after-rotate-window");
                }
                // copied from server/mod.rs run_server (lines 5856 to 5903 at f6611646)
                CtrlReq::SwapPane(dir) => {
                    unzoom_if_zoomed(&mut app);
                    let swapped = match dir.as_str() {
                        "U" => swap_pane(&mut app, FocusDir::Up),
                        "D" => swap_pane(&mut app, FocusDir::Down),
                        "L" => swap_pane(&mut app, FocusDir::Left),
                        "R" => swap_pane(&mut app, FocusDir::Right),
                        _ => swap_pane(&mut app, FocusDir::Down),
                    };
                    if swapped {
                        meta_dirty = true;
                        hook_event = Some("after-swap-pane");
                    }
                }
                CtrlReq::SwapPaneSrcDst { src, dst, detach, resp } => {
                    // Both specs resolve inside this session's AppState only;
                    // a pane of another session is "can't find pane" here.
                    unzoom_if_zoomed(&mut app);
                    match crate::window_ops::swap_pane_by_spec(&mut app, src.as_deref(), &dst, detach) {
                        Ok(swapped) => {
                            if swapped {
                                meta_dirty = true;
                                hook_event = Some("after-swap-pane");
                            }
                            let _ = resp.send(Ok(()));
                        }
                        Err(e) => {
                            app.status_message = Some((format!("swap-pane: {}", e), std::time::Instant::now(), None));
                            meta_dirty = true;
                            let _ = resp.send(Err(e));
                        }
                    }
                }
                CtrlReq::SwapPanePosition(token) => {
                    unzoom_if_zoomed(&mut app);
                    if let Some(path) = crate::window_ops::pane_path_at_position(&app, &token) {
                        if swap_pane_with_path(&mut app, path) {
                            meta_dirty = true;
                            hook_event = Some("after-swap-pane");
                        }
                    } else {
                        app.status_message = Some((format!("swap-pane: can't find pane: {}", token), std::time::Instant::now(), None));
                    }
                }
                // copied from server/mod.rs run_server (line 3946 at f6611646)
                CtrlReq::FocusPaneByIndex(idx) => {
                    let old_path = app.windows[app.active_idx].active_path.clone();
                    if let Some(pos) = idx.checked_sub(app.pane_base_index_of(app.active_idx)) {
                        switch_with_copy_save(&mut app, |app| { focus_pane_by_index(app, pos); });
                    }
                    if app.windows[app.active_idx].active_path != old_path { unzoom_if_zoomed(&mut app); }
                    let win = &mut app.windows[app.active_idx];
                    if let Some(pid) = crate::tree::get_active_pane_id(&win.root, &win.active_path) {
                        crate::tree::touch_mru(&mut win.pane_mru, pid);
                    }
                    meta_dirty = true;
                }
                // copied from server/mod.rs run_server (line 4692 at f6611646)
                CtrlReq::SetPaneStyle(style) => {
                    app.pane_style_local = true;
                    let win = &mut app.windows[app.active_idx];
                    if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                        crate::pane_style::select_pane_style(p, &style);
                    }
                }
                // copied from server/mod.rs run_server (line 4434 at f6611646)
                CtrlReq::PasteBuffer(pb, resp) => {
                    let reply = match crate::commands::run_paste_buffer(&mut app, &pb) {
                        Ok(err) => err,
                        Err(e) => Some(format!("paste-buffer: {}", e)),
                    };
                    let _ = resp.send(reply);
                    echo_pending_until = Some(Instant::now());
                }
                // copied from server/mod.rs run_server (lines 5954 to 6025 at f6611646);
                // the buffers here are the server's one set, lent for this
                // request (buffers.rs, #925)
                CtrlReq::SetNamedBuffer(name, content) => {
                    app.paste_set(&name, content);
                }
                CtrlReq::AppendNamedBuffer(name, content) => {
                    let data = format!("{}{}", app.paste_get(&name).unwrap_or(""), content);
                    app.paste_set(&name, data);
                }
                CtrlReq::ListBuffers(resp) => {
                    let _ = resp.send(app.paste_listing(false));
                }
                CtrlReq::ListBuffersFormat(resp, fmt) => {
                    let mut output = Vec::new();
                    for (i, _buf) in app.paste_buffers.iter().enumerate() {
                        set_buffer_idx_override(Some(i));
                        output.push(expand_format(&fmt, &app));
                        set_buffer_idx_override(None);
                    }
                    let mut names: Vec<String> = app.named_buffers.keys().cloned().collect();
                    names.sort();
                    for name in &names {
                        set_named_buffer_override(Some(name.clone()));
                        output.push(expand_format(&fmt, &app));
                        set_named_buffer_override(None);
                    }
                    let _ = resp.send(output.join("\n"));
                }
                CtrlReq::DeleteBuffer => {
                    if let Some(name) = app.paste_buffers.first().map(|b| b.name.clone()) {
                        app.paste_delete(&name);
                    }
                }
                CtrlReq::DeleteBufferAt(idx) => {
                    if let Some(name) = app.paste_buffers.get(idx).map(|b| b.name.clone()) {
                        app.paste_delete(&name);
                    }
                }
                CtrlReq::SetBufferCmd(set, resp) => {
                    let _ = resp.send(crate::commands::run_set_buffer_args(&mut app, &set));
                }
                CtrlReq::DeleteBufferCmd(name, resp) => {
                    let _ = resp.send(crate::commands::run_delete_buffer(&mut app, name.as_deref()));
                }
                CtrlReq::DeleteNamedBuffer(name, resp) => {
                    let found = app.paste_delete(&name);
                    if let Some(resp) = resp { let _ = resp.send(found); }
                }
                CtrlReq::PasteBufferAt(name, idx) => {
                    let text = match name {
                        Some(name) => app.paste_get(&name).map(str::to_string),
                        None => app.paste_buffers.get(idx).map(|b| b.data.clone()),
                    };
                    if let Some(text) = text {
                        let win = &mut app.windows[app.active_idx];
                        if let Some(p) = crate::tree::active_pane_mut(&mut win.root, &win.active_path).filter(|p| p.accepts_input()) {
                            let _ = write!(p.writer, "{}", text);
                        }
                    }
                }
                // copied from server/mod.rs run_server (lines 7935 to 7955 at f6611646)
                CtrlReq::ClearHistory(reset_hyperlinks) => {
                    crate::window_ops::clear_active_pane_history(&mut app, reset_hyperlinks);
                }
                // copied from server/mod.rs run_server (CtrlReq::ResetPaneTerminal
                // at 565cb99c): send-keys -R resets the pane, and scroll-on-clear
                // sends its screen to history first (#1015). With no arm here the
                // request fell to the refusal, so -R did nothing in shared mode.
                CtrlReq::ResetPaneTerminal => {
                    crate::window_ops::reset_active_pane_terminal(&mut app);
                    state_dirty = true;
                }
                CtrlReq::SaveBuffer(path) => {
                    if let Some(content) = app.paste_top() {
                        let _ = std::fs::write(&path, content);
                    }
                }
                CtrlReq::LoadBuffer(path) => {
                    if let Ok(content) = std::fs::read_to_string(&path) {
                        app.paste_add(content);
                    }
                }
                // copied from server/mod.rs run_server (line 6273 at f6611646)
                CtrlReq::RespawnPane(workdir, kill, command, empty, resp, env_sets) => {
                    let float_fi = {
                        let w = &app.windows[app.active_idx];
                        w.floating_focus.filter(|fi| *fi < w.floating.len())
                    };
                    let outcome = match float_fi {
                        Some(fi) => respawn_floating_pane(&mut app, fi, workdir.as_deref(), kill, command.as_deref(), empty),
                        None => respawn_active_pane(&mut app, Some(pty_system), workdir.as_deref(), kill, command.as_deref(), empty, &env_sets),
                    };
                    match outcome {
                        Ok(()) => {
                            hook_event = Some("after-respawn-pane");
                            let _ = resp.send(Ok(()));
                        }
                        Err(e) => {
                            let msg = format!("respawn pane failed: {}", e);
                            app.status_message = Some((msg.clone(), Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                    }
                }
                // copied from server/mod.rs run_server (lines 8588 to 8606 at df7c6968)
                CtrlReq::RespawnWindow(workdir, kill, command, resp, env_sets) => {
                    let outcome = match crate::window_ops::respawn_window_refusal(&app, app.active_idx).filter(|_| !kill) {
                        Some(cause) => Err(std::io::Error::new(std::io::ErrorKind::Other, cause)),
                        None => {
                            let idx = app.active_idx;
                            if crate::window_ops::reduce_window_to_first_pane(&mut app, idx) > 0 {
                                meta_dirty = true;
                            }
                            respawn_active_pane(&mut app, Some(pty_system), workdir.as_deref(), true, command.as_deref(), false, &env_sets)
                        }
                    };
                    match outcome {
                        Ok(()) => {
                            state_dirty = true;
                            let _ = resp.send(Ok(()));
                        }
                        Err(e) => {
                            // tmux cmd-respawn-window.c: "respawn window failed: %s".
                            let msg = format!("respawn window failed: {}", e);
                            app.status_message = Some((msg.clone(), Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                    }
                }
                // copied from server/mod.rs run_server (lines 8528 to 8543 at df7c6968)
                CtrlReq::ResizeWindow(request, resp) => {
                    match crate::resize_window::apply_resize_window(&mut app, &request) {
                        Ok(resized) => {
                            state_dirty = true;
                            meta_dirty = true;
                            if let Some(n) = control::layout_change(&app, resized.window_index, resized.area) {
                                control::emit_notification(&app, n);
                            }
                            let _ = resp.send(Ok(()));
                        }
                        Err(error) => {
                            let _ = resp.send(Err(error));
                        }
                    }
                }
                // copied from server/mod.rs run_server (lines 7530 to 7556 at df7c6968).
                // The clients are this session's own (its registry), the way a
                // per session server lists them; the CLI asks each session.
                CtrlReq::ListClients(resp) => {
                    let fmt = crate::format::default_list_clients_format();
                    let _ = resp.send(crate::format::format_list_clients(&app, fmt, None));
                }
                CtrlReq::ListClientsFormat(resp, fmt, filter) => {
                    let _ = resp.send(crate::format::format_list_clients(&app, &fmt, filter.as_deref()));
                }
                // copied from server/mod.rs run_server (lines 8090 to 8098 at df7c6968)
                CtrlReq::RefreshClient => {
                    app.shipped_image_ids.clear();
                    crate::types::invalidate_delivered_frames();
                    lp.pushed_keys.clear(); // a full repaint: every receiver is owed the frame
                    state_dirty = true;
                    meta_dirty = true;
                }
                // copied from server/mod.rs run_server (lines 7345 to 7353 at df7c6968)
                CtrlReq::FindWindow(resp, pattern) => {
                    let mut output = String::new();
                    for (i, win) in app.windows.iter().enumerate() {
                        if win.name.contains(&pattern) {
                            output.push_str(&format!("{}: {} []\n", app.win_display_index(i), win.name));
                        }
                    }
                    let _ = resp.send(output);
                }
                // copied from server/mod.rs run_server (lines 8763 to 8806 at a68ea17f).
                // Control mode on the shared server (#798 stage 3): a control client
                // of a session is that session's, as in a per session server.
                CtrlReq::ControlClientResize { client_id, window_id, size } => {
                    let old_areas: std::collections::HashMap<usize, Rect> = app
                        .windows
                        .iter()
                        .map(|window| (window.id, window.area))
                        .collect();
                    if let Some(client) = app.control_clients.get_mut(&client_id) {
                        if let Some(window_id) = window_id {
                            if let Some(size) = size {
                                client.window_sizes.insert(window_id, size);
                            } else {
                                client.window_sizes.remove(&window_id);
                            }
                        } else {
                            client.size = size;
                        }
                        if size.is_some() {
                            app.latest_size_client_id = Some(client_id);
                        }
                        if window_id.is_none() {
                            if let Some((width, height)) = size {
                                app.client_area = Rect::new(0, 0, width, height);
                                // The client's own size is what `-C WxH` set,
                                // as tmux's tty_set_size does
                                // (cmd-refresh-client.c:101), so
                                // #{client_width} and list-clients follow it.
                                app.set_control_client_size(client_id, width, height);
                            }
                        }
                        let geometry_changed = crate::resize_window::refresh_dynamic_window_sizes(&mut app);
                        if geometry_changed {
                            resize_all_panes(&mut app);
                        }
                        state_dirty = true;
                        meta_dirty = true;
                        for (idx, window) in app.windows.iter().enumerate().filter(|(_, window)| {
                            old_areas.get(&window.id).copied() != Some(window.area)
                        }) {
                            if let Some(n) = control::layout_change(&app, idx, window.area) {
                                control::emit_notification(&app, n);
                            }
                        }
                    }
                }
                // copied from server/mod.rs run_server (lines 8982 to 9066 at a68ea17f).
                // The %output of these clients comes from the loop's
                // flush_control_output, which serves every session at once.
                CtrlReq::ControlRegister { client_id, echo, notif_tx, pid, output_gate } => {
                    app.control_clients.insert(client_id, crate::types::ControlClient {
                        client_id,
                        cmd_counter: 0,
                        echo_enabled: echo,
                        notification_tx: notif_tx,
                        paused_panes: std::collections::HashSet::new(),
                        subscriptions: std::collections::HashMap::new(),
                        subscription_values: std::collections::HashMap::new(),
                        subscription_last_check: std::collections::HashMap::new(),
                        output_gate,
                        size: None,
                        window_sizes: std::collections::HashMap::new(),
                    });
                    // Register control clients with the same idempotent
                    // counter/registry invariant as normal TUI clients.
                    app.register_client_with_pid(client_id, true, pid);
                    // Its %output starts with what the panes write from now.
                    crate::control::start_consuming_output(&app);
                    // Real tmux fires server hooks (session-changed, window-add,
                    // etc.) as side effects of the initial attach-session command.
                    // iTerm2 depends on %session-changed to enable writes
                    // (_canWrite = YES) and flush its command queue. Without
                    // this notification, iTerm2 never sends any commands and
                    // sits idle forever.
                    //
                    // The unsolicited %begin/%end pair (flags=0) is emitted by
                    // connection.rs right after the DCS opener. That triggers
                    // tmuxInitialCommandDidCompleteSuccessfully in iTerm2 which
                    // queues the initialization commands. Then the
                    // %session-changed notification below enables writes so
                    // those queued commands actually get sent.
                    crate::control::emit_initial_state(&app, client_id);
                }
                CtrlReq::ControlSubscribe { client_id, name, target, format } => {
                    if let Some(cc) = app.control_clients.get_mut(&client_id) {
                        cc.subscriptions.insert(name.clone(), (target, format));
                        // Clear cached values so the first check always emits
                        clear_subscription_values(&mut cc.subscription_values, &name);
                        cc.subscription_last_check.remove(&name);
                    }
                }
                CtrlReq::ControlUnsubscribe { client_id, name } => {
                    if let Some(cc) = app.control_clients.get_mut(&client_id) {
                        cc.subscriptions.remove(&name);
                        clear_subscription_values(&mut cc.subscription_values, &name);
                        cc.subscription_last_check.remove(&name);
                    }
                }
                CtrlReq::ControlSetPauseAfter { client_id, pause_after_secs } => {
                    if let Some(cc) = app.control_clients.get_mut(&client_id) {
                        // tmux only sets or clears the flag: a pane already
                        // paused stays paused until continue.
                        cc.output_gate.set_pause_after(
                            pause_after_secs.map(|s| s.saturating_mul(1000)),
                        );
                    }
                }
                // The %continue / %pause line goes in the command's reply,
                // inside its %begin/%end block, as tmux writes it
                // (control.c control_continue_pane / control_pause_pane).
                // Sent through the writer instead, it came after the %end,
                // so a client that paused and resumed at once read the late
                // %pause as a new pause.
                CtrlReq::ControlContinuePane { client_id, pane_id, reply } => {
                    let due = app.control_clients.get_mut(&client_id)
                        .map_or(false, |cc| cc.output_gate.continue_pane(pane_id));
                    let _ = reply.send(due);
                }
                CtrlReq::ControlPausePane { client_id, pane_id, reply } => {
                    let due = app.control_clients.get_mut(&client_id)
                        .map_or(false, |cc| cc.output_gate.pause_pane(pane_id));
                    let _ = reply.send(due);
                }
                CtrlReq::ControlDeregister { client_id } => {
                    app.control_clients.remove(&client_id);
                    // Idempotent reap keeps the counter in lock-step with the
                    // registry even if a control client is deregistered twice.
                    app.reap_client(client_id);
                    if crate::resize_window::refresh_dynamic_window_sizes(&mut app) {
                        resize_all_panes(&mut app);
                        state_dirty = true;
                        meta_dirty = true;
                    }
                }
                // copied from run_server (the ConfigWarnings arm): the shared
                // CLI asks the session it made for the warnings of the config
                // load, as the per session client does (#370, #706).
                CtrlReq::ConfigWarnings(resp) => {
                    let _ = resp.send(crate::server::config_warnings_reply(&app.config_warnings));
                }
                // copied from run_server (server/mod.rs at 2014b9e8).
                CtrlReq::ListCommands(args, resp) => {
                    // An unknown or ambiguous command is the command's error.
                    let args = crate::list_commands::ListCommandsArgs::parse(&args);
                    let text = crate::list_commands::render_with_app(&app, &args)
                        .unwrap_or_else(|e| format!("ERROR: {}", e));
                    let _ = resp.send(text);
                }
                // copied from run_server (server/mod.rs at 2014b9e8, the
                // SourceFile arm), with the shared changes: the server wide
                // writes the parse applies go to every session
                // (`source::finish_source`), the job runs on that thread, and
                // there is no spare pane pool to reconcile.
                CtrlReq::SourceFile(path, done) => {
                    if crate::config::is_startup_config(&app, &path) {
                        app.defaults_suppressed = false;
                        app.key_tables.clear();
                        crate::config::populate_default_bindings(&mut app);
                    }
                    let (parsed, writes) = super::source::capturing(|| crate::config::source_runtime(&mut app, &path));
                    drop(spawn_plugin_scripts(&mut app));
                    write_config_warnings_log(&app.config_warnings);
                    resize_all_panes(&mut app);
                    state_dirty = true;
                    meta_dirty = true;
                    let job = match (parsed.lines.is_empty(), app.control_port, app.control_tx.clone()) {
                        (false, Some(port), Some(job_tx)) => Some((port, app.session_key.clone(), job_tx, parsed.lines)),
                        _ => None,
                    };
                    let started = super::source::finish_source(super::source::Pending {
                        own: app.session_id,
                        writes,
                        job,
                        errors: parsed.errors,
                        done,
                    });
                    if started {
                        app.source_jobs_running += 1;
                    }
                }
                // copied from run_server (the SourceReplay arm), the replayed
                // line's server wide writes reaching every session first.
                CtrlReq::SourceReplay(item, resp) => {
                    let (result, writes) = super::source::capturing(|| crate::config::replay_deferred_line(&mut app, &item));
                    drop(spawn_plugin_scripts(&mut app));
                    resize_all_panes(&mut app);
                    state_dirty = true;
                    meta_dirty = true;
                    super::source::finish_replay(&app, writes, result, resp);
                }
                // copied from run_server (the SourceJobDone arm).
                CtrlReq::SourceJobDone { warnings, new_from, outcome, waiter } => {
                    crate::config::finish_source_job_warnings(&mut app, &warnings, new_from);
                    if app.source_jobs_running == 0 { app.startup_numbering = false; }
                    write_config_warnings_log(&app.config_warnings);
                    state_dirty = true;
                    meta_dirty = true;
                    if let Some(waiter) = waiter {
                        let _ = waiter.send(outcome);
                    }
                }
                // copied from run_server (server/mod.rs at 6048ad78, the BreakPaneReq and
                // JoinPane arms). #798 round 22: break-pane, join-pane and move-pane
                // within the session; one naming another session never gets here
                // (`moves::cross_session_name`).
                CtrlReq::BreakPaneReq { req, print, resp } => {
                    unzoom_if_zoomed(&mut app);
                    match crate::window_ops::break_pane(&mut app, &req) {
                        Ok(broken) => {
                            crate::resize_window::refresh_dynamic_window_sizes(&mut app);
                            resize_all_panes(&mut app);
                            // break-pane puts the pane in a NEW window, which
                            // tmux links into the session: cmd-break-pane.c:182
                            // `session_attach`, and session.c:333 fires
                            // window-linked from there (issue #691).
                            notify_events.push("window-linked");
                            hook_event = Some("after-break-pane");
                            meta_dirty = true;
                            // -P prints where the pane ended up, expanded
                            // against the window it landed in, not the active
                            // one (with -d they are different windows).
                            let text = match print {
                                Some(fmt) => crate::format::expand_format_for_window(&fmt, &app, broken.win_pos),
                                None => String::new(),
                            };
                            let _ = broken.pane_id;
                            let _ = resp.send(Ok(text));
                        }
                        Err(e) => {
                            app.status_message = Some((format!("break-pane: {}", e), std::time::Instant::now(), None));
                            meta_dirty = true;
                            let _ = resp.send(Err(e));
                        }
                    }
                }
                CtrlReq::JoinPane { src_raw, src, dst, horizontal, detach, before, resp, same_window, size } => {
                    unzoom_if_zoomed(&mut app);
                    // One implementation with the embedded fallback (#725);
                    // join_pane_request resolves %id ends and answers the
                    // refusals the CLI prints at exit 1.
                    let r = crate::commands::join_pane_request(&mut app, src_raw.as_deref(), &src, &dst, horizontal, detach, before, same_window, size);
                    match r {
                        Ok(()) => {
                            resize_all_panes(&mut app);
                            hook_event = Some("after-join-pane");
                        }
                        Err(ref e) => {
                            app.status_message = Some((format!("join-pane: {}", e), std::time::Instant::now(), None));
                        }
                    }
                    let _ = resp.send(r);
                    meta_dirty = true;
                }
                // copied from run_server (server/mod.rs at d112df9e, the LinkWindowReq
                // and UnlinkWindowReq arms), r27: link-window and unlink-window within
                // one session, as the default mode runs them (a linked window there is
                // a new window marked `linked_from`, named like its source). One whose
                // -s or -t names another session is refused above
                // (`moves::cross_session_name`): one window shown by two sessions is
                // stage 3 (docs/design/multi-session-server.md, "link-window, the plan").
                // The only change is the PTY system: the dispatcher's own.
                CtrlReq::LinkWindowReq { ref src, ref dst, detach, kill, after, before, ref resp } => {
                    // link-window: within a single session, create a linked window
                    // referencing the source window. Since PTY handles can't be shared
                    // across windows, this spawns a new shell and marks it as linked.
                    //
                    // `-s` and `-t` are RAW specs resolved by the shared #602
                    // resolver, so a session qualified source (`-s sess:0`)
                    // reads, and a destination index that no window holds yet
                    // is a free slot rather than an error
                    // (CMD_FIND_WINDOW_INDEX, cmd-move-window.c:83). Both used
                    // to be `trim_start_matches(':').parse::<usize>()`, which
                    // read neither (#693 item 1).
                    let resolved = (|| -> Result<(usize, Option<usize>), String> {
                        // One window shared by two sessions cannot be
                        // expressed by two servers: refuse it rather than
                        // link this session's window of the same number.
                        for spec in [src.as_deref(), dst.as_deref()].into_iter().flatten() {
                            if let Some(s) = crate::commands::foreign_session_in_spec(&app, spec) {
                                return Err(crate::commands::cross_session_refusal("link-window", &s));
                            }
                        }
                        let spos = match src.as_deref() {
                            Some(s) => app.resolve_window_spec(s, false)?.pos()
                                .ok_or_else(|| format!("can't find window: {}", s))?,
                            None => app.active_idx,
                        };
                        let didx = match dst.as_deref() {
                            Some(d) => Some(match app.resolve_window_spec(d, true)? {
                                crate::types::WindowTarget::Pos(p) => app.win_display_index(p),
                                crate::types::WindowTarget::FreeIndex(i) => i,
                            }),
                            None => None,
                        };
                        Ok((spos, didx))
                    })();
                    match resolved {
                        Err(msg) => {
                            app.status_message = Some((format!("link-window: {}", msg), std::time::Instant::now(), None));
                            let _ = resp.send(Err(msg));
                        }
                        Ok((spos, didx)) => {
                            // -a / -b shuffle the destination up so the link
                            // lands after / before it (cmd-move-window.c:94).
                            let mut didx = didx;
                            if after || before {
                                if let Some(i) = didx.as_mut() {
                                    if after { *i += 1; }
                                    app.shuffle_window_indices_up(*i);
                                }
                            }
                            // No -t index: the first free one from the current
                            // base-index up (tmux's `-1 - base-index`, #1164).
                            if didx.is_none() {
                                didx = Some(app.next_window_index());
                            }
                            // -k kills whatever already holds the destination,
                            // otherwise an occupied index is tmux's
                            // "index in use: N" at exit 1 (server_link_window).
                            let occupied = didx.and_then(|i| app.win_pos(i));
                            // tmux selects the new link when -k removes the
                            // current window, -d or not (server_link_window,
                            // server-fn.c: "Force select/redraw if current").
                            let detach = detach && !(kill && occupied == Some(app.active_idx));
                            let mut refused = None;
                            if let Some(pos) = occupied {
                                if kill {
                                    crate::copy_mode::remove_keeping_modes(&mut app, |app| {
                                        let mut win = app.windows.remove(pos);
                                        kill_all_children(&mut win.root);
                                        app.on_window_removed(pos);
                                        // The current window slides down with the
                                        // ones after the occupant, so -d keeps it.
                                        if pos < app.active_idx {
                                            app.active_idx -= 1;
                                        }
                                        if app.active_idx >= app.windows.len() && !app.windows.is_empty() {
                                            app.active_idx = app.windows.len() - 1;
                                        }
                                    });
                                    notify_events.push("window-unlinked");
                                } else {
                                    refused = Some(format!("index in use: {}", didx.unwrap_or(0)));
                                }
                            }
                            if let Some(msg) = refused {
                                app.status_message = Some((format!("link-window: {}", msg), std::time::Instant::now(), None));
                                let _ = resp.send(Err(msg));
                            } else {
                            // The source slid down too when it came after the
                            // occupant, or the window after it was linked.
                            let spos = match occupied {
                                Some(p) if kill && p < spos => spos - 1,
                                _ => spos,
                            };
                            let spos = spos.min(app.windows.len().saturating_sub(1));
                            let src_id = app.windows[spos].id;
                            let src_name = app.windows[spos].name.clone();
                            let prev_active_id = app.windows.get(app.active_idx).map(|w| w.id);
                            match crate::pane::create_window(&*pty_system, &mut app, None, None, false) {
                                Ok(()) => {
                                    let new_idx = app.windows.len() - 1;
                                    app.windows[new_idx].linked_from = Some(src_id);
                                    app.windows[new_idx].name = src_name;
                                    let new_id = app.windows[new_idx].id;
                                    if let Some(d) = didx {
                                        if app.window_indices_valid() {
                                            // d is a display index; place the newly
                                            // created (active) linked window there.
                                            app.move_active_window_to_index(d);
                                        } else if d < new_idx {
                                            let win = app.windows.remove(new_idx);
                                            app.windows.insert(d, win);
                                            if app.active_idx > d && app.active_idx <= new_idx {
                                                app.active_idx = app.active_idx.saturating_sub(1);
                                            }
                                        }
                                    }
                                    // Without -d the linked window is selected
                                    // (tmux passes !dflag to server_link_window);
                                    // with -d the current window stays put.
                                    if detach {
                                        // Back to the window that had the focus,
                                        // with its own mode: create_window parked it.
                                        if let Some(p) = prev_active_id
                                            .and_then(|id| app.windows.iter().position(|w| w.id == id))
                                        {
                                            switch_with_copy_save(&mut app, |app| { app.active_idx = p; });
                                        }
                                    } else if let Some(p) = app.windows.iter().position(|w| w.id == new_id) {
                                        if p != app.active_idx {
                                            app.last_window_idx = app.active_idx;
                                        }
                                        app.active_idx = p;
                                    }
                                    resize_all_panes(&mut app);
                                    meta_dirty = true;
                                    hook_event = Some("window-linked");
                                    let _ = resp.send(Ok(()));
                                }
                                Err(e) => {
                                    let msg = format!("create window failed: {}", e);
                                    app.status_message = Some((format!("link-window: {}", msg), std::time::Instant::now(), None));
                                    let _ = resp.send(Err(msg));
                                }
                            }
                            }
                        }
                    }
                    // Every arm above changes something a client shows (a
                    // status message on the refusals, the window list on
                    // success), so one mark here covers them all.
                    state_dirty = true;
                }
                CtrlReq::UnlinkWindowReq { ref target, ref resp } => {
                    // tmux's unlink branch acts on `target->wl`
                    // (cmd-kill-window.c:75-83), the window its own `-t` named.
                    // psmux always removed `app.active_idx` and only looked
                    // right because the generic temp focus had moved the active
                    // window onto the target first (#693 item 2).
                    let resolved = match target.as_deref() {
                        Some(t) => app.resolve_window_spec(t, false)
                            .and_then(|w| w.pos().ok_or_else(|| format!("can't find window: {}", t))),
                        None => Ok(app.active_idx),
                    };
                    match resolved {
                        Err(msg) => {
                            app.status_message = Some((format!("unlink-window: {}", msg), std::time::Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                        Ok(removed_pos) if app.windows.len() > 1 => {
                            crate::copy_mode::remove_keeping_modes(&mut app, |app| {
                                let mut win = app.windows.remove(removed_pos);
                                kill_all_children(&mut win.root);
                                app.on_window_removed(removed_pos);
                                if removed_pos < app.active_idx {
                                    app.active_idx -= 1;
                                }
                                if app.active_idx >= app.windows.len() {
                                    app.active_idx = app.windows.len() - 1;
                                }
                            });
                            resize_all_panes(&mut app);
                            meta_dirty = true;
                            state_dirty = true;
                            hook_event = Some("window-unlinked");
                            let _ = resp.send(Ok(()));
                        }
                        Ok(_) => { let _ = resp.send(Ok(())); }
                    }
                }
                // copied from run_server (server/mod.rs at 6048ad78, the MoveWindow and
                // SwapWindow arms), #798 round 22, within the session as above.
                CtrlReq::MoveWindow { src, dst, detach, kill, renumber, after, before, resp } => {
                    // tmux cmd-move-window.c. Both outcomes mark the state
                    // dirty: an attached client renders its window list from
                    // the frame the server pushes, and with neither flag set
                    // the status bar kept the pre-move list until some
                    // UNRELATED command happened to dirty the state (#601).
                    let outcome = move_window_request(
                        &mut app, src.as_deref(), dst.as_deref(),
                        detach, kill, renumber, after, before);
                    match outcome {
                        Ok(()) => {
                            resize_all_panes(&mut app);
                            state_dirty = true;
                            meta_dirty = true;
                            let _ = resp.send(Ok(()));
                        }
                        Err(msg) => {
                            // Persistent (TUI) clients have no reply stream for
                            // this path; surface the error in the status bar
                            // like kill-window does. That message is only ever
                            // drawn if the frame is pushed, so it needs the
                            // dirty flag as much as the success path does.
                            app.status_message = Some((format!("move-window: {}", msg), Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                    }
                }
                CtrlReq::SwapWindow { src, dst, detach, resp } => {
                    // The two windows trade Vec positions while `window_indices`
                    // stays put, so they exchange display numbers (tmux swap-window
                    // swaps the two winlinks' window pointers, leaving the indices
                    // and therefore the current window NUMBER alone).
                    // #559: a spec that resolves to no window is an error the
                    // caller must see (tmux: "can't find window: N", exit 1).
                    let resolved = (|| -> Result<(usize, usize), String> {
                        // A window of another session lives in another server.
                        // The resolver drops the session part, so `xa:0` named
                        // THIS session's window 0: the swap either exited 0 doing
                        // nothing or swapped two windows of the wrong session.
                        // Refuse it the way move-window does (#602 follow up).
                        for spec in [src.as_deref(), Some(dst.as_str())].into_iter().flatten() {
                            if let Some(s) = crate::commands::foreign_session_in_spec(&app, spec) {
                                return Err(crate::commands::cross_session_refusal("swap-window", &s));
                            }
                        }
                        let spos = match src.as_deref() {
                            Some(s) => app.resolve_window_spec(s, false)?.pos()
                                .ok_or_else(|| format!("can't find window: {}", s))?,
                            None => app.active_idx,
                        };
                        let tpos = app.resolve_window_spec(&dst, false)?.pos()
                            .ok_or_else(|| format!("can't find window: {}", dst))?;
                        Ok((spos, tpos))
                    })();
                    match resolved {
                        Err(msg) => {
                            let shown = if msg.starts_with("swap-window:") { msg.clone() } else { format!("swap-window: {}", msg) };
                            app.status_message = Some((shown, Instant::now(), None));
                            state_dirty = true;
                            let _ = resp.send(Err(msg));
                        }
                        Ok((spos, tpos)) => {
                            if spos != tpos {
                                app.windows.swap(spos, tpos);
                                // tmux only re-selects WITH -d, and it selects the
                                // DESTINATION index (cmd-swap-window.c), which now
                                // holds the window that used to be the source.
                                if detach && tpos < app.windows.len() {
                                    let prev = app.active_idx;
                                    if prev != tpos {
                                        app.last_window_idx = prev;
                                        app.active_idx = tpos;
                                    }
                                }
                                resize_all_panes(&mut app);
                            }
                            // The window LIST changed even though no pane
                            // content did, so the dump-state fast path would
                            // answer "NC" and the attached client would keep
                            // rendering the old order (#601).
                            state_dirty = true;
                            meta_dirty = true;
                            // psmux extension, symmetric with after-swap-pane,
                            // which has fired since long before #691 while
                            // after-swap-window fired nothing. Upstream tmux
                            // gives neither command a hook (cmd-swap-window.c
                            // `.flags = 0`, and no swap-window entry in
                            // options-table.c's after hook list), so docs must
                            // call both psmux's own.
                            hook_event = Some("after-swap-window");
                            let _ = resp.send(Ok(()));
                        }
                    }
                }
                // copied from run_server (server/mod.rs at 6048ad78, the three
                // RenameSession arms). #798 round 22: the registry rename, so
                // the session's files, its port, `ls` and every name lookup
                // follow it. What run_server keeps in its own locals (the
                // single name guard) and what the shared server keeps for each
                // session (its peer entry: name, base, job identity) are held
                // by the loop, which moves them after this request
                // (`lp.renamed`, `server::run_request`). A grouped session keeps
                // its group's name, as in tmux (session_group is not renamed).
                CtrlReq::RenameSession(name) if crate::session::reserved_session_name_error(
                    app.socket_name.as_deref(), &name,
                ).is_some() => {
                    // Discussion #844: the new name would read back as a
                    // session of another namespace. Nothing is renamed.
                    let msg = crate::session::reserved_session_name_error(app.socket_name.as_deref(), &name).unwrap_or_default();
                    app.status_message = Some((msg, std::time::Instant::now(), None));
                    state_dirty = true;
                }
                // The base the session gets is always the prefixed name: a new
                // name `ns__x` under -L ns lands at `ns__ns__x` (discussion
                // #844), so that is what must be free.
                CtrlReq::RenameSession(name) if crate::session::rename_blocker(
                    &app.port_file_base(),
                    &crate::session::session_name_base(app.socket_name.as_deref(), &name),
                ).is_some() => {
                    // tmux: `duplicate session: NAME`, and nothing is renamed.
                    // Writing our files over a live session's orphaned it
                    // (issue #774 covers the case-only spelling of this).
                    app.status_message = Some((format!("duplicate session: {}", name), std::time::Instant::now(), None));
                    state_dirty = true;
                }
                CtrlReq::RenameSession(name) => {
                    if let Some(cmds) = app.hooks.get("before-rename-session") { let cmds = cmds.clone(); crate::commands::run_hook_commands(&mut app, &cmds); }
                    // tmux cmd-rename-session.c fires session-renamed only
                    // for a new name (an unchanged one returns early).
                    let renamed = name != app.session_name;
                    let old_path = crate::paths::port_file(&app.port_file_base());
                    let old_keypath = crate::paths::key_file(&app.port_file_base());
                    // Compute new port file base with socket_name prefix
                    let new_base = if let Some(ref sn) = app.socket_name {
                        format!("{}__{}" , sn, name)
                    } else {
                        name.clone()
                    };
                    let new_path = crate::paths::port_file(&new_base);
                    let new_keypath = crate::paths::key_file(&new_base);
                    if let Some(port) = app.control_port {
                        let _ = std::fs::remove_file(&old_path);
                        // Write this server's OWN in-memory key, NOT a copy of the
                        // old .key file. Under warm-server replenish churn the
                        // __warm__.key file may have been overwritten by a LATER warm
                        // server, so copying it would give the renamed/claimed session
                        // a key that does not match this server (seen as "Invalid
                        // session key" on a later command). app.session_key is correct.
                        let _ = std::fs::remove_file(&old_keypath);
                        let _ = std::fs::write(&new_keypath, &app.session_key);
                        // The activity stamp follows the session across the rename
                        // (issue #603); it must move BEFORE remove_session_id_file
                        // drops the old base's stamp with its .sid/.pid.
                        crate::session::carry_session_activity_file(&app.port_file_base(), &new_base);
                        // Rename .sid file to match new session name
                        crate::session::remove_session_id_file(&app.port_file_base());
                        crate::session::write_session_id_file(&new_base, app.session_id);
                        // Re-anchor the PID sentinel to the new base (issue #448):
                        // remove_session_id_file above dropped the old .pid.
                        crate::session::write_session_pid_file(&new_base, std::process::id());
                        // The new .port file goes LAST: it is the readiness beacon an
                        // attaching client polls for, so the .key/.sid/.pid it will
                        // read next must already exist when it appears (issue #496).
                        // Entries left under another spelling take this one (#774).
                        crate::session::heal_registry_spelling(&new_base);
                        let _ = std::fs::write(&new_path, port.to_string());
                    }
                    app.session_name = name;
                    // shared: the loop moves the single name guard (#505) and
                    // the peer entry onto the new name after this request.
                    lp.renamed = true;
                    // Update env so run-shell/hooks from this server target the new name
                    env::set_var("PSMUX_TARGET_SESSION", app.port_file_base());
                    // The name travels in every frame (`session_name`), and
                    // nothing else a rename touches moves combined_data_version,
                    // so without this an idle client was answered "NC" forever
                    // and its status line kept the old name (#759). Same as
                    // RenameWindow, which tmux redraws with server_status_*.
                    meta_dirty = true;
                    if renamed { notify_events.push("session-renamed"); }
                    hook_event = Some("after-rename-session");
                }
                // copied from server/mod.rs run_server (line 7621 at 6048ad78)
                CtrlReq::PipePane(cmd, stdin, stdout, toggle, mut reply) => {
                    // The `-t` target (if any) was temp-focused by the connection
                    // layer before this request ran, so the active pane here IS the
                    // requested target pane (issue #440 defect 2). The pipe binds to
                    // this concrete pane_id and keeps receiving that pane's output
                    // even after focus moves elsewhere.
                    let win = &app.windows[app.active_idx];
                    let pane_id = get_active_pane_id(&win.root, &win.active_path).unwrap_or(0);
                    service_pipe_panes(&mut app);
                    let has_existing = app.pipe_panes.iter().any(|p| p.pane_id == pane_id);
                    let mut outcome = String::new();
                    // Closing/replacing drops only this pipe's owned handles.
                    if let Some(idx) = app.pipe_panes.iter().position(|p| p.pane_id == pane_id) {
                        app.pipe_panes.remove(idx);
                    }
                    if !cmd.is_empty() && !(toggle && has_existing) {
                        // Direct file sink: the canonical tmux logging idiom
                        // `cat > file` / `cat >> file` cannot work through the
                        // Windows sink shell — PowerShell's `cat` is the
                        // Get-Content alias, never reads stdin, and exits at
                        // once, so the redirect left a 0-byte file with rc 0.
                        // Service the idiom in-process instead: the reader
                        // thread tees the pane's raw ConPTY bytes straight
                        // into the file (byte-faithful, no shell, no child to
                        // fail silently). Output direction only; `-I` and
                        // every other command shape keep the shell sink.
                        let file_sink = if stdout && !stdin {
                            crate::util::parse_cat_file_sink(&cmd)
                        } else {
                            None
                        };
                        if let Some((path, append)) = file_sink {
                            // The open runs on the server's single event loop,
                            // so it must never be a call that can stall or hit
                            // a device. A local CreateFile is microseconds;
                            // UNC/remote-drive resolution against an
                            // unreachable host blocks for tens of seconds and
                            // would freeze every pane, and a DOS device name
                            // opens the DEVICE (`cat > CON` would tee VT bytes
                            // into the server's own console). All of those are
                            // refused loudly; a sink command that reads stdin
                            // runs as a child process and stalls only itself.
                            // Known residual: a local directory junction that
                            // resolves to an unreachable target can still
                            // stall the open.
                            if let Some(reason) = crate::util::refuse_file_sink_path(&path) {
                                outcome = format!("ERROR: pipe-pane: {}: {}", reason, path);
                            } else if file_sink_drive_is_remote(&path) {
                                outcome = format!(
                                    "ERROR: pipe-pane: remote drive not supported for the direct file sink (use a sink command that reads stdin): {}",
                                    path
                                );
                            } else {
                            let mut opts = std::fs::OpenOptions::new();
                            opts.create(true).write(true);
                            if append { opts.append(true); } else { opts.truncate(true); }
                            match opts.open(&path) {
                                Ok(file) => {
                                    if let Ok(mut writers) = crate::types::PIPE_WRITERS.lock() {
                                        let output: crate::pipe_pane::PipeWriter =
                                            std::sync::Arc::new(std::sync::Mutex::new(Box::new(file)));
                                        writers.push((pane_id, output.clone()));
                                        crate::types::PIPE_PANE_COUNT
                                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        app.pipe_panes.push(PipePaneState {
                                            pane_id, process: None, input: None,
                                            pending: None, output: Some(std::sync::Arc::downgrade(&output)),
                                        });
                                    } else {
                                        // Poisoned registry: recording the pane as
                                        // piped with no writer would be exactly the
                                        // phantom pipe this change removes.
                                        outcome =
                                            "ERROR: pipe-pane: writer registry unavailable".to_string();
                                    }
                                }
                                Err(e) => {
                                    outcome = format!("ERROR: pipe-pane: can't open {}: {}", path, e);
                                }
                            }
                            }
                            // The reply channel only reaches the one-shot CLI;
                            // a pipe-pane issued from a key binding or the
                            // command prompt discards it, so mirror the
                            // failure on the status bar (same surface the
                            // shell-sink spawn failure below uses).
                            if !outcome.is_empty() {
                                app.status_message = Some((
                                    outcome.trim_start_matches("ERROR: ").to_string(),
                                    std::time::Instant::now(),
                                    None,
                                ));
                            }
                        } else {
                        // Start new pipe. Answer "accepted" BEFORE spawning:
                        // CreateProcess can stall for seconds on a cold
                        // antivirus scan of the shell image, and holding the
                        // reply hostage to it turns a successful pipe-pane
                        // into a client-side timeout error. A spawn failure
                        // is still not recorded (no phantom pipe) and is
                        // surfaced on the status bar below.
                        if let Some(tx) = reply.take() {
                            let _ = tx.send(String::new());
                        }
                        let (shell_prog, shell_args) = crate::commands::resolve_run_shell();
                        let spawn_result = {
                            let mut c = std::process::Command::new(&shell_prog);
                            for a in &shell_args { c.arg(a); }
                            c.arg(&cmd);
                            c.stdin(if stdout { std::process::Stdio::piped() } else { std::process::Stdio::null() });
                            c.stdout(if stdin { std::process::Stdio::piped() } else { std::process::Stdio::null() });
                            c.stderr(std::process::Stdio::null());
                            { use crate::platform::HideWindowCommandExt; c.hide_window(); }
                            c.spawn()
                        };
                        match spawn_result {
                            Ok(mut child) => {
                                let mut output = None;
                                if stdout {
                                    if let Some(handle) = child.stdin.take() {
                                        let sink: crate::pipe_pane::PipeWriter =
                                            std::sync::Arc::new(std::sync::Mutex::new(Box::new(handle)));
                                        if let Ok(mut writers) = crate::types::PIPE_WRITERS.lock() {
                                            writers.push((pane_id, sink.clone()));
                                            crate::types::PIPE_PANE_COUNT
                                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            output = Some(std::sync::Arc::downgrade(&sink));
                                        }
                                    }
                                }
                                let input = if stdin { child.stdout.take() } else { None };
                                app.pipe_panes.push(PipePaneState {
                                    pane_id, process: Some(child), input,
                                    pending: None, output,
                                });
                            }
                            Err(e) => {
                                // A sink that never started must not be recorded:
                                // the dead entry made a later `-o` toggle OFF a
                                // nonexistent pipe and hid the failure behind rc 0
                                // (`spawn().ok()` swallowed the error). The reply
                                // was already sent, so report where run-shell -b
                                // reports its spawn failures: the status bar.
                                app.status_message = Some((
                                    format!("pipe-pane: can't spawn sink: {}", e),
                                    std::time::Instant::now(),
                                    None,
                                ));
                            }
                        }
                        }
                    }

                    if let Some(reply) = reply {
                        let _ = reply.send(outcome);
                    }
                }
                // shared (round 22): run_server's arm (server/mod.rs line 8427
                // at 6048ad78) on the server's one channel table, which tmux
                // keeps per server (cmd-wait-for.c), not on this session's.
                CtrlReq::WaitFor(channel, op, waiter) => {
                    super::wait_for::apply(channel, op, &waiter);
                }
                // copied from server/mod.rs run_server (line 8459 at 6048ad78)
                CtrlReq::DisplayMenu(menu_def, x, y) => {
                    let menu = parse_menu_definition(&menu_def, x, y);
                    if !menu.items.is_empty() {
                        app.mode = Mode::MenuMode { menu };
                        state_dirty = true;
                    }
                }
                CtrlReq::DisplayMenuDirect(menu) => {
                    if !menu.items.is_empty() {
                        app.mode = Mode::MenuMode { menu };
                        state_dirty = true;
                    }
                }
                CtrlReq::DisplayPopup(req, reply) => {
                    // Percentages resolve against the terminal area (#154), -T
                    // and -d expand as formats (e.g. #{pane_current_path}), and
                    // the PTY child is sized to the content area of the frame
                    // it is drawn in (full size with -B, #792). No server chdir:
                    // the start directory is handed to the shell alone (#630).
                    // An EMPTY command runs an interactive shell (#351).
                    let area = (app.last_window_area.width, app.last_window_area.height);
                    let session_name = app.session_name.clone();
                    let closing = req.close_existing;
                    crate::popup::open_display_popup(&mut app, req, area, true, &session_name);
                    // A command line waits until this popup closes, as tmux's
                    // does (cmd-display-menu.c:696-703); -C closes and returns.
                    if let Some(reply) = reply {
                        if !closing && crate::popup::command_line_waits(&app) {
                            crate::popup::wait_for_popup(&mut app, reply);
                        } else {
                            let _ = reply.send(String::new());
                        }
                    }
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (line 8678 at 6048ad78)
                CtrlReq::ChooseBuffer(resp) => {
                    let _ = resp.send(app.paste_listing(true));
                }
                // copied from server/mod.rs run_server (line 8855 at 6048ad78)
                CtrlReq::PopupInput(data) => {
                    if let Mode::PopupMode { ref mut popup_pane, close, .. } = app.mode {
                        if let Some(ref mut pty) = popup_pane {
                            // Escape and C-c close it with no -E, and once its
                            // command has exited; -k lets any key close it
                            // then, and q always did (PopupClose).
                            let child_exited = matches!(pty.child.try_wait(), Ok(Some(_)));
                            if close.closes_on_key(&data, child_exited) {
                                app.mode = Mode::Passthrough;
                            } else if !child_exited {
                                let _ = pty.writer.write_all(&data);
                                let _ = pty.writer.flush();
                            }
                        } else {
                            // No PTY means static popup — 'q' closes it
                            if data == b"q" {
                                app.mode = Mode::Passthrough;
                            }
                        }
                    }
                    state_dirty = true;
                }
                // copied from server/mod.rs run_server (line 8896 at 6048ad78)
                CtrlReq::MenuSelect(idx) => {
                    if let Mode::MenuMode { ref menu } = app.mode {
                        if let Some(item) = menu.items.get(idx) {
                            if !item.is_separator && !item.command.is_empty() {
                                let cmd = item.command.clone();
                                app.mode = Mode::Passthrough;
                                // shared: a menu item naming a command the
                                // shared server does not run says so, as a
                                // binding for it does (`refused`), instead of
                                // running it in place past the router.
                                let aliases = crate::command_alias::read(&lp.aliases);
                                match super::router::first_unsupported_aliased(&cmd, |n| aliases.get(n)) {
                                    Some(name) => {
                                        app.status_message = Some((super::refused::message(&name), Instant::now(), None));
                                    }
                                    None => {
                                        let _ = execute_command_string(&mut app, &cmd);
                                        // shared: its server wide writes
                                        // (`set -g`, `bind`, ...) reach every
                                        // session, as a line's do.
                                        let writes = super::router::global_writes(&cmd);
                                        if !writes.is_empty() {
                                            super::server::spread_writes_then(app.session_id, writes, || {});
                                        }
                                    }
                                }
                                state_dirty = true;
                            }
                        }
                    }
                }
                CtrlReq::MenuNavigate(delta) => {
                    if let Mode::MenuMode { ref mut menu } = app.mode {
                        let len = menu.items.len();
                        if len > 0 {
                            if delta > 0 {
                                // Move down, skipping separators
                                let mut next = (menu.selected + 1) % len;
                                let start = next;
                                while menu.items[next].is_separator {
                                    next = (next + 1) % len;
                                    if next == start { break; }
                                }
                                menu.selected = next;
                            } else {
                                // Move up, skipping separators
                                let mut next = if menu.selected == 0 { len - 1 } else { menu.selected - 1 };
                                let start = next;
                                while menu.items[next].is_separator {
                                    next = if next == 0 { len - 1 } else { next - 1 };
                                    if next == start { break; }
                                }
                                menu.selected = next;
                            }
                            state_dirty = true;
                        }
                    }
                }
                // A command typed at the prompt that failed: its error goes to
                // the status line, as tmux's cmdq_error puts it there.
                // copied from server/mod.rs run_server (line 9082 at 6048ad78)
                CtrlReq::CustomizeMode => {
                    crate::customize::open(&mut app);
                    state_dirty = true;
                }
                CtrlReq::CustomizeNavigate(delta) => {
                    state_dirty |= crate::customize::navigate(&mut app, delta);
                }
                CtrlReq::CustomizeEdit => {
                    state_dirty |= crate::customize::open_prompt(&mut app, crate::types::CustomizePrompt::Value);
                }
                CtrlReq::CustomizePrompt(prompt) => {
                    state_dirty |= crate::customize::open_prompt(&mut app, prompt);
                }
                CtrlReq::CustomizeEditUpdate(text) => {
                    state_dirty |= crate::customize::edit_update(&mut app, text);
                }
                CtrlReq::CustomizeEditKey(key) => {
                    state_dirty |= crate::customize::edit_key(&mut app, &key);
                }
                CtrlReq::CustomizeEditText(text) => {
                    state_dirty |= crate::customize::edit_text(&mut app, &text);
                }
                CtrlReq::CustomizeEditConfirm => {
                    let done = crate::customize::submit(&mut app);
                    if let crate::customize::Submitted::Set(name, value) = &done {
                        // shared: the option is the server's in tmux
                        // (customize-mode edits the global options), so
                        // every other session gets it, and sessions
                        // made later.
                        super::server::spread_writes_then(
                            app.session_id,
                            vec![super::customize_write(&app, name, Some(value))],
                            || {},
                        );
                    }
                    state_dirty |= done != crate::customize::Submitted::Nothing;
                }
                CtrlReq::CustomizeEditCancel => {
                    state_dirty |= crate::customize::cancel(&mut app);
                }
                CtrlReq::CustomizeResetDefault => {
                    if let Some(name) = crate::customize::reset(&mut app) {
                        // shared: as for an edit, every session.
                        super::server::spread_writes_then(
                            app.session_id,
                            vec![super::customize_write(&app, &name, None)],
                            || {},
                        );
                        state_dirty = true;
                    }
                }
                CtrlReq::CustomizeFilter(text) => {
                    state_dirty |= crate::customize::set_filter(&mut app, text);
                }
                CtrlReq::CustomizeSearchAgain(dir) => {
                    state_dirty |= crate::customize::search_again(&mut app, dir);
                }
                // shared: everything else step 2 does not handle. A one shot
                // command for it was refused by the router already, so what
                // arrives here is an attached client's request (a binding,
                // the prompt, a menu). It used to vanish without a word; the
                // requesting client now says why nothing happened. Its reply
                // channel, if any, closes here.
                other => {
                    if let Some(name) = super::refused::command_name(&other) {
                        app.status_message = Some((super::refused::message(name), Instant::now(), None));
                        state_dirty = true;
                    }
                }
        }
        // copied from run_server (server/mod.rs at 86a78100, after the match):
        // notification hooks, the after-<command> hook, the focus restore.
        for event in std::mem::take(&mut notify_events) {
            let cmds: Vec<String> = app.hooks.get(event).cloned().unwrap_or_default();
            crate::commands::run_hook_commands(&mut app, &cmds);
        }
        if let Some(event) = hook_event {
            let cmds: Vec<String> = app.hooks.get(event).cloned().unwrap_or_default();
            crate::commands::run_hook_commands(&mut app, &cmds);
        }
        // copied from run_server (server/mod.rs at 6048ad78, the control mode
        // notification of after-rename-session), #798 round 22: a -CC client
        // of the renamed session is told its new name.
        if hook_event == Some("after-rename-session") && !app.control_clients.is_empty() {
            let name = app.session_name.clone();
            control::emit_notification(&app, crate::types::ControlNotification::SessionRenamed { name });
        }
        // copied from run_server (server/mod.rs at d2e34857, the
        // after-rename-window arm), #798 round 24: a -CC client of the
        // session hears %window-renamed, as in the default mode; the other
        // sessions' clients hear %unlinked-window-renamed (server.rs).
        if hook_event == Some("after-rename-window") && !app.control_clients.is_empty() && !app.windows.is_empty() {
            let active_win = &app.windows[app.active_idx.min(app.windows.len() - 1)];
            let (window_id, name) = (active_win.id, active_win.name.clone());
            control::emit_notification(&app, crate::types::ControlNotification::WindowRenamed { window_id, name });
        }
        // copied from run_server (server/mod.rs at 4681f566, "Emit control
        // mode notifications for hook events"), r27: a -CC client hears
        // %layout-change after a zoom, a move-pane, a split and the other
        // layout commands, %window-pane-changed after select-pane, and the
        // attach / detach lines, as in the default mode. The two rename arms
        // are the copies above.
        if let Some(event) = hook_event {
            if !app.control_clients.is_empty() && !app.windows.is_empty() {
                let active_win = &app.windows[app.active_idx.min(app.windows.len() - 1)];
                let win_id = active_win.id;
                let active_pane_id = get_active_pane_id(&active_win.root, &active_win.active_path).unwrap_or(0);
                match event {
                    "after-select-pane" => {
                        control::emit_notification(&app, crate::types::ControlNotification::WindowPaneChanged {
                            window_id: win_id, pane_id: active_pane_id,
                        });
                    }
                    "client-attached" => {
                        let name = app.session_name.clone();
                        control::emit_notification(&app, crate::types::ControlNotification::SessionChanged {
                            session_id: app.session_id, name,
                        });
                    }
                    "client-detached" => {
                        control::emit_notification(&app, crate::types::ControlNotification::ClientDetached {
                            client: "client".to_string(),
                        });
                    }
                    "after-split-window" | "after-resize-pane" | "after-break-pane"
                    | "after-join-pane" | "after-rotate-window" | "after-swap-pane" => {
                        let n = app.windows.iter().position(|w| w.id == win_id)
                            .and_then(|idx| control::layout_change(&app, idx, app.windows[idx].area))
                            .unwrap_or_else(|| {
                                let area = app.last_window_area;
                                let layout = format!("0000,{}x{},0,0", area.width, area.height);
                                crate::types::ControlNotification::LayoutChange {
                                    window_id: win_id,
                                    visible_layout: layout.clone(),
                                    layout,
                                    flags: String::new(),
                                }
                            });
                        control::emit_notification(&app, n);
                    }
                    _ => {}
                }
            }
        }
        temp_target::restore_temp_focus(&mut app, &mut temp_focus_restore);
        control::sync_window_changes(&mut app);
        if mutates_state {
            state_dirty = true;
        }
        if app.copy_needs_redraw {
            app.copy_needs_redraw = false;
            state_dirty = true;
        }
    }
    crate::config::restore_current_config_file(&mut current_file_restore);
    lp.state_dirty = state_dirty;
    lp.meta_dirty = meta_dirty;
    lp.echo_pending_until = echo_pending_until;
    lp.temp_focus_restore = temp_focus_restore;
    Ok(flow)
}

/// shared (#798 round 26): detach `targets`, clients of this session, the way
/// run_server's detach arms do (server/mod.rs at 572031af): a clean
/// `directive` first so the client exits instead of reconnecting on the
/// stream drop, the stream closed once the writer flushed it, the client out
/// of the registry, the dynamic window sizes recomputed, %client-detached for
/// the control clients and the client-detached hook. A detached client also
/// stops receiving this session's pushed frames.
fn detach_these(app: &mut AppState, lp: &mut SessionLoop, targets: &[u64], directive: &str, hook_event: &mut Option<&str>) {
    if targets.is_empty() {
        return;
    }
    let mut told: std::collections::HashSet<u64> = std::collections::HashSet::new();
    for cid in targets {
        if crate::types::send_directive_to_client(*cid, directive) {
            told.insert(*cid);
        }
    }
    for cid in targets {
        let tty = app
            .client_registry
            .get(cid)
            .map(|ci| ci.tty_name.clone())
            .unwrap_or_else(|| crate::types::client_tty_name(*cid, None));
        app.client_sizes.remove(cid);
        if app.client_registry.remove(cid).is_some() {
            app.attached_clients = app.attached_clients.saturating_sub(1);
        }
        lp.clients.remove(cid);
        lp.viewers.remove(cid);
        lp.pushed_keys.remove(cid);
        lp.dump_state_seen_full.remove(cid);
        if !control::detach_control_client(app, *cid) {
            if told.contains(cid) {
                crate::types::shutdown_client_stream_after_flush(*cid);
            } else {
                crate::types::shutdown_client_stream(*cid);
            }
        }
        control::emit_notification(app, crate::types::ControlNotification::ClientDetached { client: tty });
    }
    if app.latest_client_id.map_or(false, |c| !app.client_registry.contains_key(&c)) {
        app.latest_client_id = app.client_registry.keys().max().copied();
    }
    if crate::resize_window::refresh_dynamic_window_sizes(app) {
        resize_all_panes(app);
    }
    *hook_event = Some("client-detached");
}
