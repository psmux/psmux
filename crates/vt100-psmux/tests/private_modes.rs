// The modes behind #{pane_private_modes}, #{keypad_flag},
// #{keypad_cursor_flag}, #{insert_flag} and #{wrap_flag}. The expected lists
// are tmux 3.8's #{pane_private_modes} for the same output, measured
// (format_cb_pane_private_modes, format.c:2156-2206 at tag 3.8), except for
// X10 tracking (9), which tmux does not implement.

use vt100_psmux::Parser;

fn modes(bytes: &[u8]) -> Vec<u16> {
    let mut parser = Parser::default();
    parser.process(bytes);
    parser.screen().private_modes()
}

#[test]
fn a_fresh_screen_has_autowrap_and_the_cursor() {
    assert_eq!(modes(b""), vec![7, 25]);
}

#[test]
fn modes_are_listed_in_tmux_order() {
    assert_eq!(modes(b"\x1b[?1000h\x1b[?1006h\x1b[?2004h"), vec![7, 25, 1000, 1006, 2004]);
    assert_eq!(
        modes(b"\x1b[?1h\x1b[?6h\x1b[?12h\x1b[?1002h\x1b[?1004h\x1b[?1005h\x1b[?2004h"),
        vec![1, 6, 7, 12, 25, 1002, 1004, 1005, 2004],
    );
}

#[test]
fn one_mouse_tracking_mode_at_a_time() {
    assert_eq!(modes(b"\x1b[?1000h\x1b[?1003h"), vec![7, 25, 1003]);
    assert_eq!(modes(b"\x1b[?1003h\x1b[?1000h"), vec![7, 25, 1000]);
}

#[test]
fn x10_tracking_is_9_not_1000() {
    assert_eq!(modes(b"\x1b[?9h"), vec![7, 9, 25]);
}

#[test]
fn the_blink_counts_only_when_set_by_mode_12() {
    assert_eq!(modes(b"\x1b[?12h\x1b[2 q"), vec![7, 25]);
    assert_eq!(modes(b"\x1b[?12h\x1b[1 q"), vec![7, 12, 25]);
    assert_eq!(modes(b"\x1b[1 q"), vec![7, 25]);
    assert_eq!(modes(b"\x1b[?12h\x1b[0 q"), vec![7, 25]);
}

#[test]
fn theme_updates_are_2031_last() {
    assert_eq!(modes(b"\x1b[?2031h"), vec![7, 25, 2031]);
    assert_eq!(modes(b"\x1b[?2004h\x1b[?2031h"), vec![7, 25, 2004, 2031]);
    assert_eq!(modes(b"\x1b[?2004h\x1b[?2031h\x1b[?2031l"), vec![7, 25, 2004]);
    assert_eq!(modes(b"\x1b[?2031h\x1bc"), vec![7, 25]);
}

#[test]
fn autowrap_and_the_cursor_can_be_off() {
    assert_eq!(modes(b"\x1b[?7l\x1b[?25l"), Vec::<u16>::new());
}

#[test]
fn a_full_reset_puts_the_defaults_back() {
    assert_eq!(modes(b"\x1b[?1h\x1b[?1000h\x1b=\x1b[4h\x1bc"), vec![7, 25]);
}

#[test]
fn keypad_cursor_keys_insert_and_wrap() {
    let mut parser = Parser::default();
    let flags = |p: &Parser| {
        let s = p.screen();
        (s.application_keypad(), s.application_cursor(), s.insert_mode(), s.autowrap())
    };
    assert_eq!(flags(&parser), (false, false, false, true));
    parser.process(b"\x1b=\x1b[?1h\x1b[4h\x1b[?7l");
    assert_eq!(flags(&parser), (true, true, true, false));
    parser.process(b"\x1b>\x1b[?1l\x1b[4l\x1b[?7h");
    assert_eq!(flags(&parser), (false, false, false, true));
}
