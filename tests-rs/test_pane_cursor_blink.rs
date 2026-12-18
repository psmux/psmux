// The cursor a client draws for the active pane: the pane's DECSCUSR shape
// and its `CSI ? 12 h` / `CSI ? 12 l` blink, over the `cursor-style` and
// `cursor-blink` options, as tmux's `tty_update_cursor` (tty.c:789-848 at tag
// 3.8). Each case is what tmux 3.8 wrote to its terminal for the same pane
// output and option, measured under script(1) with TERM=xterm-256color.

use super::pane_cursor_blink;
use crate::rendering::effective_cursor_code;

/// What the client writes for a pane that wrote `bytes`: the DECSCUSR code,
/// and the blink on its own (DEC private mode 12) when no shape is drawn.
fn cursor(bytes: &[u8], option_code: u8, option_blink: Option<bool>) -> (u8, Option<bool>) {
    let mut parser = vt100::Parser::new(24, 80, 0);
    parser.process(bytes);
    let screen = parser.screen();
    // The pane's reader keeps the shape from the raw bytes; the parser's
    // agrees with it here.
    let shape = screen.cursor_style();
    let blink = pane_cursor_blink(shape, screen);
    let code = effective_cursor_code((shape != 0).then_some(shape), blink, option_code);
    let mode12 = if code == 0 { blink.or(option_blink) } else { None };
    (code, mode12)
}

#[test]
fn nothing_asked_writes_nothing() {
    assert_eq!(cursor(b"", 0, None), (0, None));
}

#[test]
fn mode_12_alone_is_the_blink_on_its_own() {
    // tmux: `ESC[?12;25h` (cvvis), then `ESC[?12l` (cnorm).
    assert_eq!(cursor(b"\x1b[?12h", 0, None), (0, Some(true)));
    assert_eq!(cursor(b"\x1b[?12h\x1b[?12l", 0, None), (0, Some(false)));
}

#[test]
fn mode_12_changes_the_blink_of_the_pane_shape() {
    // tmux: `ESC[4 q` then `ESC[3 q`; `ESC[1 q`, `ESC[2 q`, `ESC[3 q`.
    assert_eq!(cursor(b"\x1b[4 q\x1b[?12h", 0, None), (3, None));
    assert_eq!(cursor(b"\x1b[1 q\x1b[?12l", 0, None), (2, None));
    assert_eq!(cursor(b"\x1b[1 q\x1b[?12l\x1b[3 q", 0, None), (3, None));
}

#[test]
fn mode_12_changes_the_blink_of_the_option_shape() {
    // cursor-style blinking-block: `ESC[2 q`, then `ESC[1 q`.
    assert_eq!(cursor(b"\x1b[?12l", 1, None), (2, None));
    assert_eq!(cursor(b"\x1b[?12l\x1b[?12h", 1, None), (1, None));
    // cursor-style block: `ESC[1 q`, then `ESC[2 q`.
    assert_eq!(cursor(b"\x1b[?12h", 2, None), (1, None));
    assert_eq!(cursor(b"\x1b[?12h\x1b[?12l", 2, None), (2, None));
}

#[test]
fn decscusr_0_hands_the_blink_back_to_the_options() {
    // cursor-style bar: `ESC[5 q` after `ESC[?12h`, `ESC[6 q` after `ESC[0 q`.
    assert_eq!(cursor(b"\x1b[?12h", 6, None), (5, None));
    assert_eq!(cursor(b"\x1b[?12h\x1b[0 q", 6, None), (6, None));
    // With no shape anywhere the blink is cursor-blink's again.
    assert_eq!(cursor(b"\x1b[?12h\x1b[0 q", 0, Some(false)), (0, Some(false)));
    assert_eq!(cursor(b"\x1b[?12h\x1b[0 q", 0, None), (0, None));
}

#[test]
fn the_pane_blink_wins_over_cursor_blink() {
    assert_eq!(cursor(b"\x1b[?12h", 0, Some(false)), (0, Some(true)));
    assert_eq!(cursor(b"\x1b[?12l", 0, Some(true)), (0, Some(false)));
}

#[test]
fn a_full_reset_keeps_the_shape_and_drops_the_blink() {
    // tmux: `ESC[5 q`, `ESC[6 q` after RIS, `ESC[5 q` after `ESC[?12h`.
    assert_eq!(cursor(b"\x1b[5 q", 0, None), (5, None));
    assert_eq!(cursor(b"\x1b[5 q\x1bc", 0, None), (6, None));
    assert_eq!(cursor(b"\x1b[5 q\x1bc\x1b[?12h", 0, None), (5, None));
}

#[test]
fn a_shape_the_reader_dropped_takes_only_a_mode_12_blink() {
    // The reader lets go of the shape when the program leaves the alternate
    // screen; the parser still has it, and its blink is not mode 12's.
    let mut parser = vt100::Parser::new(24, 80, 0);
    parser.process(b"\x1b[1 q");
    assert_eq!(pane_cursor_blink(0, parser.screen()), None);
    parser.process(b"\x1b[?12l");
    assert_eq!(pane_cursor_blink(0, parser.screen()), Some(false));
}

#[test]
fn the_layout_carries_the_blink_and_leaves_it_out_when_unset() {
    let leaf = |extra: &str| {
        format!(
            r#"{{"type":"leaf","id":1,"rows":24,"cols":80,"cursor_row":0,"cursor_col":0,{extra}"active":true,"copy_mode":false,"scroll_offset":0,"sel_start_row":null,"sel_start_col":null,"sel_end_row":null,"sel_end_col":null}}"#
        )
    };
    let blink_of = |json: &str| match serde_json::from_str::<crate::layout::LayoutJson>(json).unwrap() {
        crate::layout::LayoutJson::Leaf { cursor_blink, .. } => cursor_blink,
        crate::layout::LayoutJson::Split { .. } => panic!("a leaf parsed as a split"),
    };
    assert_eq!(blink_of(&leaf(r#""cursor_blink":true,"#)), Some(true));
    assert_eq!(blink_of(&leaf(r#""cursor_blink":false,"#)), Some(false));
    assert_eq!(blink_of(&leaf("")), None);
    let none = serde_json::from_str::<crate::layout::LayoutJson>(&leaf("")).unwrap();
    assert!(!serde_json::to_string(&none).unwrap().contains("cursor_blink"));
}
