// Issue #1240: a pane that got shorter lost the rows that no longer fit. They
// move from the top of the screen into the history, as in tmux. Which rows go
// with text below the cursor is what the inbox conhost (Windows 11 26300) and
// OpenConsole did with the same screens: the host repaints its own rows after
// a resize, so the two have to agree.

use vt100_psmux as vt100;

const COLS: u16 = 40;
const ROWS: u16 = 10;

fn parser(scrollback_len: usize, bytes: &str) -> vt100::Parser {
    let mut parser = vt100::Parser::new(ROWS, COLS, scrollback_len);
    parser.process(bytes.as_bytes());
    parser
}

/// `line1` to `line<n>`, with the cursor at the end of the last one.
fn lines(n: usize) -> String {
    want(1, n).join("\r\n")
}

fn want(from: usize, to: usize) -> Vec<String> {
    (from..=to).map(|i| format!("line{}", i)).collect()
}

/// The history, oldest first, then the view back at the live screen.
fn history(parser: &mut vt100::Parser) -> Vec<String> {
    let filled = parser.screen().scrollback_filled();
    let mut out = Vec::new();
    for offset in (1..=filled).rev() {
        parser.screen_mut().set_scrollback(offset);
        out.push(screen(parser).first().cloned().unwrap_or_default());
    }
    parser.screen_mut().set_scrollback(0);
    out
}

/// The visible rows, trailing blank rows dropped.
fn screen(parser: &vt100::Parser) -> Vec<String> {
    let mut rows: Vec<String> =
        parser.screen().rows(0, COLS).map(|r| r.trim_end().to_string()).collect();
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    rows
}

#[test]
fn a_full_screen_sends_its_top_rows_to_the_history() {
    let mut p = parser(100, &lines(25));
    p.screen_mut().set_size(4, COLS);
    assert_eq!(history(&mut p), want(1, 21));
    assert_eq!(screen(&p), want(22, 25));
    assert_eq!(p.screen().cursor_position(), (3, 6));
}

#[test]
fn shrinking_and_growing_again_neither_loses_nor_repeats_a_row() {
    let mut p = parser(100, &lines(25));
    for rows in [4, ROWS, 6, 1, ROWS] {
        p.screen_mut().set_size(rows, COLS);
        let mut all = history(&mut p);
        all.extend(screen(&p));
        assert_eq!(all, want(1, 25), "{} rows", rows);
    }
}

#[test]
fn rows_with_no_text_under_the_cursor_go_first() {
    let mut p = parser(100, &lines(3));
    p.screen_mut().set_size(4, COLS);
    assert_eq!(p.screen().scrollback_filled(), 0);
    assert_eq!(screen(&p), want(1, 3));
    assert_eq!(p.screen().cursor_position(), (2, 5));

    // Spaces, coloured or not, are not text.
    let mut p = parser(100, &format!("\x1b[10;1H\x1b[7m   \x1b[m\x1b[H{}", lines(3)));
    p.screen_mut().set_size(4, COLS);
    assert_eq!(p.screen().scrollback_filled(), 0);
}

#[test]
fn text_under_the_cursor_stays_while_the_cursor_does() {
    // 10 rows of text with the cursor on the sixth.
    let text = format!("{}\x1b[6;1H", lines(10));
    let mut p = parser(100, &text);
    p.screen_mut().set_size(7, COLS);
    assert_eq!(history(&mut p), want(1, 3));
    assert_eq!(screen(&p), want(4, 10));
    assert_eq!(p.screen().cursor_position(), (2, 0));

    let mut p = parser(100, &text);
    p.screen_mut().set_size(4, COLS);
    assert_eq!(history(&mut p), want(1, 5));
    assert_eq!(screen(&p), want(6, 9));
    assert_eq!(p.screen().cursor_position(), (0, 0));
}

#[test]
fn the_saved_cursor_stays_on_its_line() {
    let mut p = parser(100, &format!("{}\x1b[8;3H\x1b7\x1b[10;1H", lines(10)));
    p.screen_mut().set_size(4, COLS);
    p.process(b"\x1b8");
    assert_eq!(p.screen().cursor_position(), (1, 2));
}

#[test]
fn the_history_limit_holds() {
    let mut p = parser(3, &lines(10));
    p.screen_mut().set_size(4, COLS);
    assert_eq!(history(&mut p), want(4, 6));
    assert_eq!(screen(&p), want(7, 10));

    let mut p = parser(0, &lines(10));
    p.screen_mut().set_size(4, COLS);
    assert_eq!(p.screen().scrollback_filled(), 0);
    assert_eq!(screen(&p), want(7, 10));
    assert_eq!(p.screen().cursor_position(), (3, 6));
}

#[test]
fn the_main_screen_keeps_its_rows_under_the_alternate_one() {
    let mut p = parser(100, &format!("{}\x1b[?1049h\x1b[H{}", lines(10), "alt\r\n".repeat(9)));
    p.screen_mut().set_size(4, COLS);
    assert_eq!(p.screen().active_scrollback_filled(), 0);
    assert_eq!(screen(&p), vec!["alt"; 3]);
    p.process(b"\x1b[?1049l");
    assert_eq!(history(&mut p), want(1, 6));
    assert_eq!(screen(&p), want(7, 10));
    assert_eq!(p.screen().cursor_position(), (3, 6));
}

#[test]
fn the_alternate_screen_keeps_its_top_unless_the_cursor_is_below() {
    let mut p = parser(100, &format!("\x1b[?1049h\x1b[H{}\x1b[3;1H", lines(10)));
    p.screen_mut().set_size(4, COLS);
    assert_eq!(screen(&p), want(1, 4));
    assert_eq!(p.screen().cursor_position(), (2, 0));

    let mut p = parser(100, &format!("\x1b[?1049h\x1b[H{}", lines(10)));
    p.screen_mut().set_size(4, COLS);
    assert_eq!(screen(&p), want(7, 10));
    assert_eq!(p.screen().cursor_position(), (3, 6));
}

#[test]
fn a_scrolled_view_stays_on_what_it_showed() {
    let mut p = parser(100, &lines(25));
    p.screen_mut().set_scrollback(5);
    p.screen_mut().set_size(4, COLS);
    assert_eq!(screen(&p), want(11, 14));
}

#[test]
fn a_narrower_screen_sends_whole_lines() {
    let long = "x".repeat(30);
    let mut p = parser(100, &format!("{}\r\n{}", long, lines(9)));
    p.screen_mut().set_size(9, 20);
    p.screen_mut().set_size(9, COLS);
    assert_eq!(history(&mut p), vec![long]);
}
