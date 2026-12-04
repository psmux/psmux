//! wait-for channels: the state machine of tmux's cmd-wait-for.c.
//!
//! Based on the channel semantics of PR #968 by MattKotsenas.
//!
//! A channel holds a `woken` latch, the waiters of `wait-for ch`, a lock and
//! the FIFO of `wait-for -L ch` callers queued behind it. The server loop
//! applies each request to its table ([`apply`]); the connection that sent it
//! sleeps on its [`Waiter`] until the request resolves, so a one-shot
//! `wait-for ch` reply is held open until `wait-for -S ch` (the CLI reads to
//! EOF). A connection whose client went away cancels its waiter, and a
//! cancelled waiter is skipped by `-S` and by the `-U` handoff, so a dead
//! waiter never swallows a signal or ends up holding a lock.

use crate::types::{WaitChannel, WaitForOp};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Where one wait-for request stands.
#[derive(Clone, Debug, PartialEq)]
pub enum WaitState {
    /// Sent, not yet seen by the server loop.
    Sent,
    /// Queued on its channel: a wait with no signal yet, a lock held by
    /// someone else.
    Queued,
    /// Resolved: the command finished.
    Done,
    /// The command failed with this message (`-U` of an unlocked channel).
    Failed(String),
    /// Its client went away (or could not wait) before it resolved.
    Cancelled,
}

/// One request's rendezvous between the server loop and its connection.
pub struct Waiter {
    state: Mutex<WaitState>,
    cv: Condvar,
}

impl Waiter {
    pub fn new() -> Arc<Waiter> {
        Arc::new(Waiter { state: Mutex::new(WaitState::Sent), cv: Condvar::new() })
    }

    /// Move to `to` unless already cancelled or resolved. Returns whether it
    /// moved, so the caller knows a cancelled waiter did not take the wake.
    fn set(&self, to: WaitState) -> bool {
        let Ok(mut s) = self.state.lock() else { return false };
        if matches!(*s, WaitState::Sent | WaitState::Queued) {
            *s = to;
            self.cv.notify_all();
            true
        } else {
            false
        }
    }

    pub fn state(&self) -> WaitState {
        self.state.lock().map(|s| s.clone()).unwrap_or(WaitState::Cancelled)
    }

    /// Cancel unless resolved; returns the final state.
    pub fn cancel(&self) -> WaitState {
        self.set(WaitState::Cancelled);
        self.state()
    }

    /// Wait for the request to resolve. `block` false returns once the server
    /// loop has seen it, cancelling a queued wait (an attached client's
    /// command prompt or key binding must never stall). Otherwise sleeps on
    /// the condition variable, and every `tick` asks `client_gone`; a gone
    /// client cancels the wait.
    pub fn wait(&self, block: bool, tick: Duration, client_gone: &mut dyn FnMut() -> bool) -> WaitState {
        let Ok(mut s) = self.state.lock() else { return WaitState::Cancelled };
        loop {
            match &*s {
                WaitState::Sent => {}
                WaitState::Queued if block => {}
                WaitState::Queued => {
                    drop(s);
                    return self.cancel();
                }
                done => return done.clone(),
            }
            let Ok((g, timeout)) = self.cv.wait_timeout(s, tick) else { return WaitState::Cancelled };
            s = g;
            if timeout.timed_out() && matches!(*s, WaitState::Sent | WaitState::Queued) {
                // Never peek under the lock: the server loop resolves meanwhile.
                drop(s);
                if !block || client_gone() {
                    return self.cancel();
                }
                let Ok(g) = self.state.lock() else { return WaitState::Cancelled };
                s = g;
            }
        }
    }
}

fn wake(w: &Arc<Waiter>) -> bool {
    w.set(WaitState::Done)
}

fn queue(w: &Arc<Waiter>) {
    w.set(WaitState::Queued);
}

/// Apply one request to `table`, as tmux's cmd_wait_for_exec does.
pub(crate) fn apply(table: &mut HashMap<String, WaitChannel>, channel: String, op: WaitForOp, waiter: &Arc<Waiter>) {
    let ch = table.entry(channel.clone()).or_default();
    match op {
        WaitForOp::Signal => {
            // Signals only the waiters still there; with none, the signal is
            // latched for the next wait, and a second unanswered signal
            // drops the latch again (cmd_wait_for_remove in tmux).
            let mut any = false;
            for w in ch.waiters.drain(..) {
                any |= wake(&w);
            }
            if !any {
                ch.woken = !ch.woken;
            }
            wake(waiter);
        }
        WaitForOp::Wait => {
            if ch.woken {
                if wake(waiter) {
                    ch.woken = false;
                }
            } else {
                ch.waiters.retain(|w| w.state() != WaitState::Cancelled);
                queue(waiter);
                ch.waiters.push(Arc::clone(waiter));
            }
        }
        WaitForOp::Lock => {
            if !ch.locked {
                if wake(waiter) {
                    ch.locked = true;
                }
            } else {
                ch.lockers.retain(|w| w.state() != WaitState::Cancelled);
                queue(waiter);
                ch.lockers.push_back(Arc::clone(waiter));
            }
        }
        WaitForOp::Unlock => {
            if !ch.locked {
                waiter.set(WaitState::Failed(format!("channel {} not locked", channel)));
            } else {
                // Hand the lock to the first queued locker still waiting.
                ch.locked = false;
                while let Some(next) = ch.lockers.pop_front() {
                    if wake(&next) {
                        ch.locked = true;
                        break;
                    }
                }
                wake(waiter);
            }
        }
    }
    if let Some(ch) = table.get(&channel) {
        if !ch.locked && !ch.woken && ch.waiters.is_empty() && ch.lockers.is_empty() {
            table.remove(&channel);
        }
    }
}

/// The client of a one-shot connection is gone: its end closed or reset.
/// Bytes waiting to be read mean it is still there.
/// Peeks without blocking, so the check costs a few syscalls and no wait.
pub(crate) fn peer_gone(s: &std::net::TcpStream) -> bool {
    let mut b = [0u8; 1];
    let _ = s.set_nonblocking(true);
    let gone = match s.peek(&mut b) {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) => !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut),
    };
    let _ = s.set_nonblocking(false);
    gone
}

/// How often a pending wait looks at its client's socket. The CLI looks at
/// the server's end on the same one second tick.
pub(crate) const CLIENT_CHECK_TICK: Duration = Duration::from_millis(1000);

#[cfg(test)]
#[path = "../../tests-rs/test_wait_for_state.rs"]
mod test_wait_for_state;
