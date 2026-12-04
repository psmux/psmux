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

use crate::types::{WaitChannel, WaitForOp};
use std::collections::HashMap;
use std::sync::Mutex;

static CHANNELS: Mutex<Option<HashMap<String, WaitChannel>>> = Mutex::new(None);

/// Apply one wait-for request to the server's table: the operations of
/// run_server's `CtrlReq::WaitFor` arm (server/mod.rs at 6048ad78), on the
/// server wide table instead of the session's.
pub(crate) fn apply(channel: String, op: WaitForOp) {
    let Ok(mut guard) = CHANNELS.lock() else { return };
    let table = guard.get_or_insert_with(HashMap::new);
    apply_to(table, channel, op);
}

pub(crate) fn apply_to(table: &mut HashMap<String, WaitChannel>, channel: String, op: WaitForOp) {
    match op {
        WaitForOp::Lock => {
            let entry = table.entry(channel).or_insert_with(|| WaitChannel { locked: false, waiters: Vec::new() });
            entry.locked = true;
        }
        WaitForOp::Unlock => {
            if let Some(ch) = table.get_mut(&channel) {
                ch.locked = false;
                for waiter in ch.waiters.drain(..) {
                    let _ = waiter.send(());
                }
            }
        }
        WaitForOp::Signal => {
            if let Some(ch) = table.get_mut(&channel) {
                for waiter in ch.waiters.drain(..) {
                    let _ = waiter.send(());
                }
            }
        }
        WaitForOp::Wait => {
            table.entry(channel).or_insert_with(|| WaitChannel { locked: false, waiters: Vec::new() });
        }
    }
}

/// Whether the server's table holds `channel` locked (tests and diagnostics).
pub(crate) fn is_locked(channel: &str) -> bool {
    CHANNELS
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|t| t.get(channel).map(|c| c.locked)))
        .unwrap_or(false)
}
