//! `cursor-style` and `cursor-blink` per session in the shared server.
//!
//! Both options live in the process environment (`PSMUX_CURSOR_STYLE`,
//! `PSMUX_CURSOR_BLINK`: config.rs and options.rs write them, and
//! `rendering::configured_cursor_code` and `blink_only_mode` read them for the
//! frame). A per session server is one session, so that is the session's
//! value. The shared server holds every session of the namespace in one
//! process, so `set -t s cursor-style bar` changed the cursor of every
//! session, and a client that switched from s to t was told nothing (tmux
//! keeps the option per window and sends the other window's cursor,
//! tty_update_cursor, tty.c at tag 3.8).
//!
//! So each session keeps its own copy (`SessionLoop::cursor_env`), and the
//! loop puts it in the environment while the session runs (`enter`, from
//! server.rs `enter`) and takes back what the session set (`leave`). A new
//! session starts from the server's own values (`baseline`: the environment
//! the server started with), then its config and the replayed `set -g` writes
//! (`begin_new_session` / `adopt`). A `set -g` reaches every session as
//! before: the router delivers it to each, and each records it while entered.
//!
//! Between sessions the environment keeps the last entered session's values,
//! as `set_shared_host_colors` keeps its colours: a pane's reader thread
//! answers DECRQSS (#1081, pane.rs `cursor_style_reply`) from the environment
//! off the loop thread, so the server's baseline there would answer every
//! pane with the option unset.

use std::sync::Mutex;

const VARS: [&str; 2] = ["PSMUX_CURSOR_STYLE", "PSMUX_CURSOR_BLINK"];

/// The two variables' values, `None` for unset.
pub(crate) type CursorEnv = [Option<String>; 2];

static BASELINE: Mutex<Option<CursorEnv>> = Mutex::new(None);

pub(crate) fn read() -> CursorEnv {
    VARS.map(|v| std::env::var(v).ok())
}

pub(crate) fn write(values: &CursorEnv) {
    for (var, value) in VARS.iter().zip(values.iter()) {
        match value {
            Some(v) => std::env::set_var(var, v),
            None => std::env::remove_var(var),
        }
    }
}

/// The server's own values: the environment at the first call (the server
/// calls `init_baseline` before its first session).
pub(crate) fn baseline() -> CursorEnv {
    let mut g = BASELINE.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(read).clone()
}

pub(crate) fn init_baseline() {
    let _ = baseline();
}

/// Before a new session's config runs: the environment as the server started.
/// Returns what was there, for `adopt`.
pub(crate) fn begin_new_session() -> CursorEnv {
    let saved = read();
    write(&baseline());
    saved
}

/// After a new session's config and replayed writes: its values, and the
/// environment as it was before `begin_new_session`.
pub(crate) fn adopt(saved: &CursorEnv) -> CursorEnv {
    let mine = read();
    write(saved);
    mine
}

/// A session starts running: its values in the environment.
pub(crate) fn enter(own: &CursorEnv) {
    write(own);
}

/// A session stops running: what it set is kept as its own.
pub(crate) fn leave(own: &mut CursorEnv) {
    *own = read();
}

#[cfg(test)]
#[path = "../../../tests-rs/test_shared_cursor_env.rs"]
mod tests_shared_cursor_env;
