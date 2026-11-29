// The squelch that hides a warm pane's injected `cd <dir>; cls` ends on a
// screen clear. ConPTY clears the screen on its own too: a repaint is
// `CSI ?25l CSI 2J CSI m CSI H OSC 0 title`, and one can land in the middle of
// the injected line's echo, before the shell has run any of it. Under load the
// real `cls` then came up to 1.6 s later, and the attached client showed the
// server's start directory and psmux's own `cd` for all that time. A gate
// decides whether a clear is the one the squelch waits for.

use vt100_psmux as vt100;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The repaint ConPTY sent mid-echo on psmux-s3 (Windows 11 26200).
const CONPTY_REPAINT: &[u8] =
    b"\x1b[?25l\x1b[2J\x1b[m\x1b[H\x1b]0;Administrator: C:\\Program Files\\PowerShell\\7\\pwsh.exe\x07";
/// What pwsh's `cls` reached the parser as through ConPTY in the same runs.
const CLS: &[u8] = b"\x1b[H\x1b[?25h\x1b[3J";

fn armed(gate: Option<vt100::SquelchClearGate>) -> vt100::Parser {
    let mut p = vt100::Parser::new(24, 80, 0);
    p.process(b"PS C:\\start> cd 'C:\\Users\\me'; try {");
    p.screen_mut().set_squelch_clear_pending(true);
    p.screen_mut().set_squelch_clear_gate(gate);
    p
}

#[test]
fn without_a_gate_any_clear_ends_the_squelch() {
    let mut p = armed(None);
    p.process(CONPTY_REPAINT);
    assert!(p.screen().squelch_cleared());
    assert!(!p.screen().squelch_clear_armed());
}

#[test]
fn a_refused_clear_leaves_the_squelch_armed_for_the_next_one() {
    let ran = Arc::new(AtomicBool::new(false));
    let r = ran.clone();
    let mut p = armed(Some(vt100::SquelchClearGate::new(move || r.load(Ordering::SeqCst))));

    // ConPTY repaints while the line is still being echoed: not the end.
    p.process(CONPTY_REPAINT);
    assert!(!p.screen().squelch_cleared(), "a repaint before the line ran must not end the squelch");
    assert!(p.screen().squelch_clear_armed());

    // The shell runs the line: its cd moves the process, then cls clears.
    ran.store(true, Ordering::SeqCst);
    p.process(CLS);
    assert!(p.screen().squelch_cleared());
    assert!(!p.screen().squelch_clear_armed());
}

#[test]
fn the_gate_is_dropped_once_the_squelch_has_ended() {
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let a = asked.clone();
    let mut p = armed(Some(vt100::SquelchClearGate::new(move || {
        a.fetch_add(1, Ordering::SeqCst);
        true
    })));
    p.process(CLS);
    assert!(p.screen_mut().take_squelch_cleared());
    // Later clears belong to the user and are not asked about.
    p.process(b"\x1b[2J\x1b[3J");
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(!p.screen().squelch_cleared());
}

#[test]
fn disarming_drops_the_gate() {
    let mut p = armed(Some(vt100::SquelchClearGate::new(|| false)));
    p.screen_mut().set_squelch_clear_pending(false);
    p.screen_mut().set_squelch_clear_pending(true);
    p.process(CLS);
    assert!(p.screen().squelch_cleared(), "a fresh arm without a gate counts the clear");
}
