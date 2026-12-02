// Issue #1139: over SSH, an SGR mouse report that arrives in two pieces was
// typed into the pane as text, and psmux asked the outer terminal for all
// motion tracking (1003) even when no pane wanted it, which multiplied the
// reports that could be split.
//
// These tests pin the parser decision (a `[<b;x;yM` that follows an Escape
// which timed out is the rest of a mouse report, anything else is text, and
// nothing typed is ever lost), the SSH escape wait, and the mouse modes the
// VT input path asks for.

use super::*;
use crossterm::event::{MouseEventKind, KeyCode, KeyModifiers};

fn feed_all(p: &mut VtParser, s: &str, out: &mut Vec<Event>) {
    for ch in s.chars() {
        p.feed(ch, &mut |e| out.push(e));
    }
}

fn flush(p: &mut VtParser, out: &mut Vec<Event>) {
    p.flush_escape(&mut |e| out.push(e));
}

fn chars_of(out: &[Event]) -> String {
    out.iter()
        .filter_map(|e| match e {
            Event::Key(k) if k.modifiers.is_empty() => match k.code {
                KeyCode::Char(c) => Some(c),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn escapes_in(out: &[Event]) -> usize {
    out.iter()
        .filter(|e| matches!(e, Event::Key(k) if k.code == KeyCode::Esc))
        .count()
}

fn mice_in(out: &[Event]) -> Vec<(MouseEventKind, u16, u16)> {
    out.iter()
        .filter_map(|e| match e {
            Event::Mouse(m) => Some((m.kind, m.column, m.row)),
            _ => None,
        })
        .collect()
}

// ── The classifier ──────────────────────────────────────────────────────

#[test]
fn tail_classifier_accepts_only_a_whole_sgr_tail() {
    assert_eq!(sgr_mouse_tail_state("["), MouseTail::Partial);
    assert_eq!(sgr_mouse_tail_state("[<"), MouseTail::Partial);
    assert_eq!(sgr_mouse_tail_state("[<35;74"), MouseTail::Partial);
    assert_eq!(sgr_mouse_tail_state("[<35;74;39"), MouseTail::Partial);
    assert_eq!(sgr_mouse_tail_state("[<35;74;39M"), MouseTail::Complete);
    assert_eq!(sgr_mouse_tail_state("[<0;1;1m"), MouseTail::Complete);
    assert_eq!(sgr_mouse_tail_state("[<64;1000;2000M"), MouseTail::Complete);
}

#[test]
fn tail_classifier_rejects_anything_a_person_would_type() {
    for s in [
        "[a", "[[", "[A", "[<a", "[<;", "[<35;;1M", "[<35;74M", "[<35;74;39;1M",
        "[<35;74;39x", "[<12345", "[<1;2;3M ", "[<M", "x",
    ] {
        assert_eq!(sgr_mouse_tail_state(s), MouseTail::Invalid, "{s:?}");
    }
}

// ── The parser, case by case from the issue's table ────────────────────

#[test]
fn whole_report_is_a_mouse_event() {
    let mut p = VtParser::new();
    let mut out = Vec::new();
    feed_all(&mut p, "\x1b[<35;73;39M", &mut out);
    assert_eq!(mice_in(&out), vec![(MouseEventKind::Moved, 72, 38)]);
    assert_eq!(chars_of(&out), "");
}

#[test]
fn report_split_after_esc_is_not_typed_into_the_pane() {
    // The reader's escape wait ran out between the ESC and the rest.
    let mut p = VtParser::new();
    let mut out = Vec::new();
    feed_all(&mut p, "\x1b", &mut out);
    flush(&mut p, &mut out);
    assert_eq!(escapes_in(&out), 1, "the Escape cannot be told from a key press yet");
    feed_all(&mut p, "[<35;74;39M", &mut out);
    assert_eq!(chars_of(&out), "", "no report text may reach the pane");
    assert_eq!(mice_in(&out), vec![(MouseEventKind::Moved, 73, 38)]);
}

#[test]
fn report_split_after_esc_arriving_in_pieces_still_decodes() {
    let mut p = VtParser::new();
    let mut out = Vec::new();
    feed_all(&mut p, "\x1b", &mut out);
    flush(&mut p, &mut out);
    feed_all(&mut p, "[<3", &mut out);
    // A reader wait that ends while the tail is still partial replays it,
    // so only a tail that keeps coming is decoded.  Here it keeps coming.
    feed_all(&mut p, "5;74;39M", &mut out);
    assert_eq!(chars_of(&out), "");
    assert_eq!(mice_in(&out).len(), 1);
}

#[test]
fn report_split_after_csi_entry_still_decodes() {
    // ESC[ then a pause: the parser waits in CSI state, as tmux waits for a
    // partial key, and the whole report decodes.
    let mut p = VtParser::new();
    let mut out = Vec::new();
    feed_all(&mut p, "\x1b[", &mut out);
    flush(&mut p, &mut out);
    feed_all(&mut p, "<35;76;39M", &mut out);
    assert_eq!(escapes_in(&out), 0);
    assert_eq!(chars_of(&out), "");
    assert_eq!(mice_in(&out), vec![(MouseEventKind::Moved, 75, 38)]);
}

#[test]
fn escape_then_ordinary_typing_is_unchanged() {
    let mut p = VtParser::new();
    let mut out = Vec::new();
    feed_all(&mut p, "\x1b", &mut out);
    flush(&mut p, &mut out);
    feed_all(&mut p, "hello", &mut out);
    assert_eq!(escapes_in(&out), 1);
    assert_eq!(chars_of(&out), "hello");
}

#[test]
fn escape_then_bracket_text_is_replayed_without_loss() {
    // vim: Esc, then `[[` and `[c` are real motions.
    for typed in ["[[", "[c", "[<a", "[<35;x", "[<35;74;39;1M", "[A"] {
        let mut p = VtParser::new();
        let mut out = Vec::new();
        feed_all(&mut p, "\x1b", &mut out);
        flush(&mut p, &mut out);
        feed_all(&mut p, typed, &mut out);
        // A held prefix goes out at the next wait expiry at the latest.
        flush(&mut p, &mut out);
        assert_eq!(chars_of(&out), typed, "typed {typed:?}");
        assert!(mice_in(&out).is_empty());
        assert_eq!(escapes_in(&out), 1);
    }
}

#[test]
fn lone_bracket_after_escape_is_released_by_the_wait() {
    let mut p = VtParser::new();
    let mut out = Vec::new();
    feed_all(&mut p, "\x1b", &mut out);
    flush(&mut p, &mut out);
    feed_all(&mut p, "[", &mut out);
    assert!(p.has_pending_escape(), "the reader must keep a short wait armed");
    assert_eq!(chars_of(&out), "");
    flush(&mut p, &mut out);
    assert_eq!(chars_of(&out), "[");
    assert!(!p.has_pending_escape());
}

#[test]
fn bracket_with_no_timed_out_escape_before_it_is_plain_text() {
    let mut p = VtParser::new();
    let mut out = Vec::new();
    feed_all(&mut p, "a[<35;74;39M", &mut out);
    assert_eq!(chars_of(&out), "a[<35;74;39M");
    assert!(mice_in(&out).is_empty());
    assert!(!p.has_pending_escape());
}

#[test]
fn only_the_character_right_after_the_escape_opens_a_tail() {
    let mut p = VtParser::new();
    let mut out = Vec::new();
    feed_all(&mut p, "\x1b", &mut out);
    flush(&mut p, &mut out);
    feed_all(&mut p, "x[<35;74;39M", &mut out);
    assert_eq!(chars_of(&out), "x[<35;74;39M");
    assert!(mice_in(&out).is_empty());
}

#[test]
fn a_new_escape_inside_a_held_tail_starts_its_own_sequence() {
    let mut p = VtParser::new();
    let mut out = Vec::new();
    feed_all(&mut p, "\x1b", &mut out);
    flush(&mut p, &mut out);
    feed_all(&mut p, "[<3\x1b[<35;80;40M", &mut out);
    assert_eq!(chars_of(&out), "[<3");
    assert_eq!(mice_in(&out), vec![(MouseEventKind::Moved, 79, 39)]);
}

#[test]
fn a_double_escape_key_press_is_unchanged() {
    let mut p = VtParser::new();
    let mut out = Vec::new();
    feed_all(&mut p, "\x1b", &mut out);
    flush(&mut p, &mut out);
    feed_all(&mut p, "\x1b", &mut out);
    flush(&mut p, &mut out);
    assert_eq!(escapes_in(&out), 2);
    assert!(!p.has_pending_escape());
}

#[test]
fn esc_and_a_letter_together_is_still_alt() {
    // Without a timed out Escape in between nothing is held.
    let mut p = VtParser::new();
    let mut out = Vec::new();
    feed_all(&mut p, "\x1ba", &mut out);
    assert!(out.iter().any(|e| matches!(e, Event::Key(k)
        if k.code == KeyCode::Char('a') && k.modifiers == KeyModifiers::ALT)));
}

// ── Escape wait and mouse modes ────────────────────────────────────────

#[test]
fn ssh_escape_wait_honours_escape_time_above_the_local_ceiling() {
    assert_eq!(ssh_escape_wait_for(0), 1);
    assert_eq!(ssh_escape_wait_for(10), 10);
    assert_eq!(ssh_escape_wait_for(200), 200);
    assert_eq!(ssh_escape_wait_for(500), 500);
    assert_eq!(ssh_escape_wait_for(60_000), SSH_ESCAPE_CEILING_MS);
    // The local path keeps its 50 ms ceiling (typing latency, #841).
    assert_eq!(escape_wait_for(200), ESC_COALESCE_MS);
    assert_eq!(escape_wait_for(10), ssh_escape_wait_for(10), "same default wait on both paths");
}

#[test]
fn vt_mouse_modes_ask_for_all_motion_only_when_a_pane_wants_it() {
    let button = std::str::from_utf8(vt_mouse_enable_bytes(false)).unwrap();
    assert!(!button.contains("?1003h"), "{button:?}");
    assert!(button.contains("?1000h") && button.contains("?1002h") && button.contains("?1006h"));
    // 1003l must come before the 1000h/1002h it would otherwise cancel on a
    // single mode terminal (xterm, kitty, VTE).
    let off = button.find("?1003l").expect("conhost's ?1003h must be undone");
    assert!(off < button.find("?1000h").unwrap() && off < button.find("?1002h").unwrap());

    let all = std::str::from_utf8(vt_mouse_enable_bytes(true)).unwrap();
    assert!(all.contains("?1003h") && !all.contains("?1003l"));
    let last = |s: &str, m: &str| s.rfind(m).unwrap();
    assert!(last(all, "?1003h") > last(all, "?1002h"), "1003 has to be the mode left on");
}
