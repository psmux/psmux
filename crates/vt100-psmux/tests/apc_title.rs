// An APC string, ESC _ ... ST, sets the title as OSC 0 and OSC 2 do
// (input_exit_apc, input.c:2793-2810 at tag 3.8). vte drops an APC without a
// word to its performer, so vt100 never saw one. Every expectation is what
// tmux 3.8 showed for the same bytes in WSL, except the kitty graphics case,
// which follows tmux after 3.8 (42374342).

use vt100_psmux as vt100;

fn parser(bytes: &[u8]) -> vt100::Parser {
    let mut parser = vt100::Parser::new(5, 40, 0);
    parser.process(bytes);
    parser
}

fn title(bytes: &[u8]) -> String {
    parser(bytes).screen().title().to_string()
}

fn row0(p: &vt100::Parser) -> String {
    p.screen().contents().lines().next().unwrap_or("").to_string()
}

#[test]
fn an_apc_sets_the_title() {
    assert_eq!(title(b"\x1b_apctitle\x1b\\"), "apctitle");
}

#[test]
fn semicolons_and_utf8_are_kept() {
    assert_eq!(title(b"\x1b_a;b;c\x1b\\"), "a;b;c");
    assert_eq!(title("\x1b_日本\x1b\\".as_bytes()), "日本");
}

#[test]
fn c0_controls_inside_are_dropped_and_do_not_end_it() {
    // input.c:734-736: BEL ends an OSC but not an APC.
    assert_eq!(title(b"\x1b_a\x07b\x1b\\"), "ab");
    assert_eq!(title(b"\x1b_a\tb\x1b\\"), "ab");
}

#[test]
fn esc_can_and_sub_end_it_and_what_follows_is_read() {
    let p = parser(b"\x1b_apcx\x1b[mrest");
    assert_eq!(p.screen().title(), "apcx");
    assert_eq!(row0(&p), "rest");
    let p = parser(b"\x1b_apccan\x18rest");
    assert_eq!(p.screen().title(), "apccan");
    assert_eq!(row0(&p), "rest");
    let p = parser(b"\x1b_apcsub\x1arest");
    assert_eq!(p.screen().title(), "apcsub");
    assert_eq!(row0(&p), "rest");
}

#[test]
fn its_text_is_not_printed() {
    let p = parser(b"a\x1b_hidden\x1b\\b");
    assert_eq!(row0(&p), "ab");
}

#[test]
fn invalid_utf8_leaves_the_title() {
    assert_eq!(title(b"\x1b]2;before\x07\x1b_a\xffb\x1b\\"), "before");
}

#[test]
fn an_empty_apc_empties_the_title() {
    assert_eq!(title(b"\x1b]2;before\x07\x1b_\x1b\\"), "");
}

#[test]
fn apc_and_osc_titles_apply_in_the_order_written() {
    assert_eq!(title(b"\x1b_first\x1b\\\x1b]2;second\x07"), "second");
    assert_eq!(title(b"\x1b]2;first\x07\x1b_second\x1b\\"), "second");
    // The ESC of `ESC _` ends the OSC first, unterminated.
    assert_eq!(title(b"\x1b]2;os\x1b_inner\x1b\\"), "inner");
}

#[test]
fn one_apc_after_another() {
    assert_eq!(title(b"\x1b_a\x1b_b\x1b\\"), "b");
    assert_eq!(title(b"\x1b_a\x1b\\\x1b_b\x1b\\"), "b");
}

#[test]
fn a_kitty_graphics_command_is_not_a_title() {
    assert_eq!(title(b"\x1b]2;before\x07\x1b_Gf=100;AAAA\x1b\\"), "before");
    assert_eq!(title(b"\x1b_G\x1b\\"), "G");
}

#[test]
fn an_apc_inside_a_passthrough_is_not_taken() {
    // A program wrapping an APC for the outer terminal, as kitty graphics
    // and others do inside tmux: the body is the outer terminal's.
    assert_eq!(title(b"\x1b]2;before\x07\x1bPtmux;\x1b\x1b_inner\x1b\x1b\\\x1b\\"), "before");
    assert_eq!(title(b"\x1bPtmux;\x1b\x1b_inner\x1b\x1b\\\x1b\\\x1b_after\x1b\\"), "after");
}

#[test]
fn an_apc_after_a_sixel_in_the_same_read() {
    let sixel = b"\x1bPq#0;2;0;0;0#0~~\x1b\\";
    let mut bytes = sixel.to_vec();
    bytes.extend_from_slice(b"\x1b_a\x1b\\");
    assert_eq!(title(&bytes), "a");
    bytes.extend_from_slice(b"\x1b]2;b\x07");
    assert_eq!(title(&bytes), "b");
}

#[test]
fn split_at_every_byte() {
    let bytes = b"x\x1b]2;one\x07\x1b_two\x1b\\y\x1b_three\x18z";
    for cut in 0..=bytes.len() {
        let mut p = vt100::Parser::new(5, 40, 0);
        p.process(&bytes[..cut]);
        p.process(&bytes[cut..]);
        assert_eq!(p.screen().title(), "three", "cut at {cut}");
        assert_eq!(row0(&p), "xyz", "cut at {cut}");
    }
}

#[test]
fn one_byte_at_a_time() {
    let mut p = vt100::Parser::new(5, 40, 0);
    for b in b"a\x1b_ti\x07tle\x1b\\b" {
        p.process(&[*b]);
    }
    assert_eq!(p.screen().title(), "title");
    assert_eq!(row0(&p), "ab");
}

#[test]
fn a_string_over_input_buffer_size_is_dropped() {
    // input.c:1282-1301. Every other APC in this file is shorter than this.
    vt100::set_input_buffer_size(64);
    let long = format!("\x1b]2;before\x07\x1b_{}\x1b\\", "x".repeat(100));
    assert_eq!(title(long.as_bytes()), "before");
    let short = format!("\x1b_{}\x1b\\", "y".repeat(40));
    assert_eq!(title(short.as_bytes()), "y".repeat(40));
}
