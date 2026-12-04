//! wait-for channels of the shared server, one table for the whole server
//! (#798, round 22).
//!
//! tmux keeps its channels in a file static (`wait_channels`, cmd-wait-for.c),
//! so every session of a server names the same channel: `wait-for -S ch` sent
//! to one session reaches `ch` as another session of the server knows it, and
//! never a channel of another server. A per session server keeps them in its
//! `AppState` (`wait_channels`), which is the whole server there. The shared
//! server holds many sessions in one process, so it keeps one table here
//! instead of one per session, and its dispatch arm applies each request to it
//! exactly as run_server's arm applies it to `app.wait_channels`. Each server
//! is its own process, so this table is per server, as tmux's is per socket.

use crate::server::wait_for::Waiter;
use crate::types::{WaitChannel, WaitForOp};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

static CHANNELS: Mutex<Option<HashMap<String, WaitChannel>>> = Mutex::new(None);

/// Apply one wait-for request to the server's table: the state machine of
/// server/wait_for.rs that run_server's `CtrlReq::WaitFor` arm applies, on
/// the server wide table instead of the session's.
pub(crate) fn apply(channel: String, op: WaitForOp, waiter: &Arc<Waiter>) {
    let Ok(mut guard) = CHANNELS.lock() else { return };
    let table = guard.get_or_insert_with(HashMap::new);
    crate::server::wait_for::apply(table, channel, op, waiter);
}

/// Whether the server's table holds `channel` locked (tests and diagnostics).
pub(crate) fn is_locked(channel: &str) -> bool {
    CHANNELS
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|t| t.get(channel).map(|c| c.locked)))
        .unwrap_or(false)
}
