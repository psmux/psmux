//! The hooks a shell's OSC 133 marks run: `pane-shell-prompt` for `A` and
//! `N`, `pane-command-started` for `C` and `pane-command-finished` for `D`, as
//! tmux's `input_osc_133` fires them (input.c:3266-3337 at tag 3.8).
//!
//! The pane's parser thread finds the events ([`vt100::Screen::take_shell_events`])
//! but cannot run commands, so it hands them here, and the server loop that
//! has the pane runs each event's hook in order, with the pane as the
//! target, as tmux runs it for the pane the mark came from
//! (`cmd_find_from_pane` in `input_fire_command_event` and
//! `events_fire_pane`). `#{pane_id}` and `#{pane_command_status}` in the
//! hook's commands are that pane's, not the active pane's.
//!
//! The pane's prompt and command themselves live in its screen
//! ([`vt100::ShellCommand`]), where the formats read them.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::types::{AppState, TempTarget};

/// Events waiting for the server loop, pane by pane in the order they came.
static WAITING: Mutex<Vec<(usize, vt100::ShellEvent)>> = Mutex::new(Vec::new());
static ANY_WAITING: AtomicBool = AtomicBool::new(false);

/// Hand a pane's events to the server loop. A pane holds at most
/// [`vt100::MAX_SHELL_EVENTS`] here, as in its screen; the rest are lost
/// rather than running hooks without bound. The caller wakes the loop.
pub(crate) fn queue(pane_id: usize, events: Vec<vt100::ShellEvent>) {
    if events.is_empty() {
        return;
    }
    let Ok(mut waiting) = WAITING.lock() else { return };
    let held = waiting.iter().filter(|(id, _)| *id == pane_id).count();
    let room = vt100::MAX_SHELL_EVENTS.saturating_sub(held);
    waiting.extend(events.into_iter().take(room).map(|e| (pane_id, e)));
    ANY_WAITING.store(!waiting.is_empty(), Ordering::Release);
}

/// Run the hooks of the waiting events of the panes `owns` says this server
/// has. One atomic load while none waits. An event whose hook is not set
/// costs a lookup and nothing else. True when a hook ran, so its commands'
/// changes go out with a frame.
pub(crate) fn serve(app: &mut AppState, owns: impl Fn(&AppState, usize) -> bool) -> bool {
    if !ANY_WAITING.load(Ordering::Acquire) {
        return false;
    }
    let mine: Vec<(usize, vt100::ShellEvent)> = {
        let Ok(mut waiting) = WAITING.lock() else { return false };
        let (mine, rest) = waiting.drain(..).partition(|(id, _)| owns(app, *id));
        *waiting = rest;
        ANY_WAITING.store(!waiting.is_empty(), Ordering::Release);
        mine
    };
    let mut ran = false;
    for (pane_id, event) in mine {
        ran |= run_hook(app, pane_id, event.hook());
    }
    ran
}

/// Whether an event of one of `app`'s panes waits here. One atomic load while
/// none waits.
pub(crate) fn waits_for(app: &AppState) -> bool {
    ANY_WAITING.load(Ordering::Acquire)
        && WAITING.lock().is_ok_and(|waiting| waiting.iter().any(|(id, _)| crate::clipboard_read::has_pane(app, *id)))
}

/// Run `hook` with `pane_id` as the target, as a command with `-t %id` runs.
/// Nothing when the hook is not set or the pane has gone. True when it ran.
pub(crate) fn run_hook(app: &mut AppState, pane_id: usize, hook: &str) -> bool {
    if !app.hooks.contains_key(hook) || !crate::clipboard_read::has_pane(app, pane_id) {
        return false;
    }
    // The window holding the marking pane keeps its own active pane: the
    // temporary focus below makes the marking pane active there, and
    // restore_temp_focus puts back only the current window's, so a mark in
    // a pane of another window would otherwise become that window's active
    // pane. tmux runs the hook with the pane as target and changes no focus.
    let owner = app.windows.iter().find_map(|w| {
        crate::tree::find_path_by_id(&w.root, pane_id)?;
        Some((w.id, crate::tree::get_active_pane_id(&w.root, &w.active_path)?))
    });
    let target = TempTarget { pane: Some(pane_id), pane_is_id: true, ..Default::default() };
    let mut saved = None;
    let ran = crate::server::temp_target::apply_temp_target(app, &mut saved, &target).is_ok();
    if ran {
        crate::commands::fire_hooks(app, hook);
    }
    crate::server::temp_target::restore_temp_focus(app, &mut saved);
    if let Some((wid, was_active)) = owner {
        if let Some(w) = app.windows.iter_mut().find(|w| w.id == wid) {
            if let Some(path) = crate::tree::find_path_by_id(&w.root, was_active) {
                w.active_path = path;
            }
        }
    }
    ran
}

/// Drop the waiting events of panes no server has, so a pane that went away
/// cannot keep them here.
pub(crate) fn drop_orphans(live: impl Fn(usize) -> bool) {
    if !ANY_WAITING.load(Ordering::Acquire) {
        return;
    }
    if let Ok(mut waiting) = WAITING.lock() {
        waiting.retain(|(id, _)| live(*id));
        ANY_WAITING.store(!waiting.is_empty(), Ordering::Release);
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_shell_events.rs"]
mod tests;
