// The squelch over a warm pane's injected `cd <dir>; cls` (test_warm_pane
// TEST 9). ConPTY repaints the screen with its own CSI 2J, and one landed in
// the middle of the injected line's echo, before the shell had run any of it:
// on psmux-s3 under load the attached client then showed the server's start
// directory and psmux's own `cd` for up to 1.3 s (4 of 12 trials). A clear only
// ends the squelch once the process has left the directory it was in when the
// line was written. Registered from src/pane.rs.

use super::*;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

const STALE: &str = r"C:\vmfarm-work\run\startdir";
const HOME: &str = r"C:\Users\psmuxtest";
/// The repaint ConPTY sent mid-echo, and what pwsh's `cls` arrived as.
const CONPTY_REPAINT: &[u8] =
    b"\x1b[?25l\x1b[2J\x1b[m\x1b[H\x1b]0;Administrator: C:\\Program Files\\PowerShell\\7\\pwsh.exe\x07";
const CLS: &[u8] = b"\x1b[H\x1b[?25h\x1b[3J";

/// 0: still in STALE, 1: moved to HOME, 2: unreadable.
fn reader(state: Arc<AtomicU8>) -> impl Fn(u32) -> Option<String> + Send + Sync + 'static {
    move |_pid| match state.load(Ordering::SeqCst) {
        0 => Some(STALE.to_string()),
        1 => Some(HOME.to_string()),
        _ => None,
    }
}

fn gate(state: &Arc<AtomicU8>) -> vt100::SquelchClearGate {
    rehome_clear_gate(42, STALE.to_string(), reader(state.clone()))
}

fn armed(state: &Arc<AtomicU8>) -> vt100::Parser {
    let mut p = vt100::Parser::new(30, 120, 0);
    p.process(b"PS C:\\vmfarm-work\\run\\startdir> ");
    p.screen_mut().set_squelch_clear_pending(true);
    p.screen_mut().set_squelch_clear_gate(Some(gate(state)));
    p.process(b" cd 'C:\\Users\\psmuxtest'; try {");
    p
}

#[test]
fn a_conpty_repaint_before_the_line_runs_keeps_the_pane_hidden() {
    let state = Arc::new(AtomicU8::new(0));
    let mut p = armed(&state);
    p.process(CONPTY_REPAINT);
    assert!(!p.screen().squelch_cleared(), "the repaint came while the shell was still in the start dir");
    assert!(p.screen().squelch_clear_armed(), "so the squelch waits for the next clear");

    // The shell runs the line: SetCurrentDirectory moves it, then cls.
    state.store(1, Ordering::SeqCst);
    p.process(CLS);
    assert!(p.screen().squelch_cleared(), "the clear after the move is the line's own");
    assert!(!p.screen().squelch_clear_armed());
}

#[test]
fn a_clear_after_the_move_ends_the_squelch_at_once() {
    let state = Arc::new(AtomicU8::new(1));
    let mut p = armed(&state);
    p.process(CLS);
    assert!(p.screen().squelch_cleared());
}

#[test]
fn an_unreadable_process_counts_the_clear_as_before() {
    let state = Arc::new(AtomicU8::new(2));
    let mut p = armed(&state);
    p.process(CONPTY_REPAINT);
    assert!(p.screen().squelch_cleared());
}

#[test]
fn the_stale_directory_is_compared_as_a_directory() {
    // A reading of the same folder in another spelling is still the start
    // directory, so it still refuses the clear.
    for spelling in [r"C:\vmfarm-work\run\startdir\", r"c:\VMFARM-WORK\run\startdir", "C:/vmfarm-work/run/startdir"] {
        let s = spelling.to_string();
        let g = rehome_clear_gate(7, STALE.to_string(), move |_| Some(s.clone()));
        let mut p = vt100::Parser::new(10, 40, 0);
        p.screen_mut().set_squelch_clear_pending(true);
        p.screen_mut().set_squelch_clear_gate(Some(g));
        p.process(CONPTY_REPAINT);
        assert!(!p.screen().squelch_cleared(), "{spelling} is the start directory");
    }
}

#[test]
fn the_fallback_outlasts_a_slow_shell() {
    // Under load pwsh took up to 1.6 s to run the line; the fallback must not
    // reveal the pane before that.
    assert!(REHOME_SQUELCH_FALLBACK >= Duration::from_millis(2000));
}
