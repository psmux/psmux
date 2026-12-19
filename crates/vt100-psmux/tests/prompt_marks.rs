// OSC 133 line marks, which copy mode's next-prompt and previous-prompt walk.
// tmux sets them in `input_osc_133` (input.c:3266-3337 at tag 3.8), keeps
// them through `CSI 2 K` (`screen_write_clearline`, screen-write.c:1617-1650)
// and loses them when a line is cleared whole (`grid_clear_lines`,
// grid.c:764-783).

use vt100_psmux as vt100;

const COLS: u16 = 20;

fn parser(rows: u16) -> vt100::Parser {
    let mut p = vt100::Parser::new(rows, COLS, 100);
    p.screen_mut().set_scroll_on_clear(false);
    p
}

fn a() -> &'static str {
    "\x1b]133;A\x1b\\"
}

fn c() -> &'static str {
    "\x1b]133;C\x07"
}

/// The text of line `line`, counted from the oldest line in the history.
fn text(p: &mut vt100::Parser, line: usize) -> String {
    let history = p.screen().active_scrollback_filled();
    let row = if line < history {
        p.screen_mut().set_scrollback(history - line);
        0
    } else {
        p.screen_mut().set_scrollback(0);
        line - history
    };
    let t = p.screen().rows(0, COLS).nth(row).unwrap_or_default().trim_end().to_string();
    p.screen_mut().set_scrollback(0);
    t
}

/// Every prompt line, walking up from the bottom.
fn prompts_up(p: &vt100::Parser, output: bool) -> Vec<usize> {
    let s = p.screen();
    let mut line = s.active_scrollback_filled() + usize::from(s.size().0);
    let mut out = Vec::new();
    while let Some(l) = s.prompt_line(line, false, output) {
        out.push(l);
        line = l;
    }
    out
}

/// A shell session that scrolls: lines 0 to 6 are `pre`, `P1> cmd`, `o1`,
/// `o2`, `P2> cmd`, `o3` and `P3> `, and a four row screen keeps 0 to 2 in
/// the history.
fn session() -> vt100::Parser {
    let mut p = parser(4);
    p.process(
        format!(
            "pre\r\n{a}P1> cmd\r\n{c}o1\r\no2\r\n{a}P2> cmd\r\n{c}o3\r\n{a}P3> ",
            a = a(),
            c = c()
        )
        .as_bytes(),
    );
    p
}

#[test]
fn marks_stay_on_their_lines_into_the_history() {
    let mut p = session();
    assert_eq!(p.screen().active_scrollback_filled(), 3);
    assert_eq!(prompts_up(&p, false), vec![6, 4, 1]);
    assert_eq!(prompts_up(&p, true), vec![5, 2]);
    assert_eq!(text(&mut p, 1), "P1> cmd");
    assert_eq!(text(&mut p, 2), "o1");
    let s = p.screen();
    assert_eq!(s.prompt_line(1, true, false), Some(4));
    assert_eq!(s.prompt_line(4, true, false), Some(6));
    assert_eq!(s.prompt_line(6, true, false), None);
    assert_eq!(s.prompt_line(0, false, false), None);
    assert_eq!(s.prompt_line(2, true, true), Some(5));
}

#[test]
fn the_scroll_offset_does_not_change_the_numbering() {
    let mut p = session();
    p.screen_mut().set_scrollback(2);
    assert_eq!(p.screen().prompt_line(6, false, false), Some(4));
}

#[test]
fn which_kinds_mark_a_prompt() {
    // tmux switches on the first character only, and `P` is a continuation
    // prompt when it carries `k=s` (input.c:3292-3301).
    for (osc, marked) in [
        ("133;A", true),
        ("133;N", true),
        ("133;AX", true),
        ("133;A;cl=m;aid=7", true),
        ("133;P", true),
        ("133;P;k=i", true),
        ("133;P;k=s", false),
        ("133;P;k=i;k=s", false),
        ("133;P;k=sx", true),
        ("133;B", false),
        ("133;I", false),
        ("133;D;0", false),
        ("133;C", false),
        ("133;Z", false),
        ("133", false),
        ("633;A", false),
    ] {
        for end in ["\x07", "\x1b\\"] {
            let mut p = parser(4);
            p.process(format!("x\r\n\x1b]{osc}{end}y").as_bytes());
            assert_eq!(p.screen().prompt_line(4, false, false) == Some(1), marked, "{osc:?}");
        }
    }
}

#[test]
fn only_c_marks_the_output() {
    for (osc, marked) in [("133;C", true), ("133;C;cmdline_url=ls", true), ("133;A", false), ("133;D", false)] {
        let mut p = parser(4);
        p.process(format!("x\r\n\x1b]{osc}\x07y").as_bytes());
        assert_eq!(p.screen().prompt_line(4, false, true) == Some(1), marked, "{osc:?}");
    }
}

#[test]
fn the_mark_goes_on_the_cursor_line() {
    // Wherever the cursor is, not where the last text was.
    let mut p = parser(6);
    p.process(format!("one\r\ntwo\x1b[4;3H{}", a()).as_bytes());
    assert_eq!(p.screen().prompt_line(6, false, false), Some(3));
}

#[test]
fn erase_line_keeps_the_mark() {
    // A shell redrawing its prompt line erases it first.
    for erase in ["\x1b[2K", "\x1b[K", "\r\x1b[K", "\r\x1b[0K", "\x1b[20G\x1b[1K"] {
        let mut p = parser(4);
        p.process(format!("x\r\n{}P> abc{erase}P> ", a()).as_bytes());
        assert_eq!(p.screen().prompt_line(4, false, false), Some(1), "{erase:?}");
    }
}

#[test]
fn erase_display_drops_the_marks_of_whole_lines() {
    let marked = |p: &vt100::Parser| p.screen().prompt_line(4, false, false) == Some(1);
    // From the first column the cursor's line goes whole.
    let mut p = parser(4);
    p.process(format!("x\r\n{}P> \r\x1b[J", a()).as_bytes());
    assert!(!marked(&p), "CSI J from column 0");
    // From a later column it does not.
    let mut p = parser(4);
    p.process(format!("x\r\n{}P> \x1b[J", a()).as_bytes());
    assert!(marked(&p), "CSI J from column 3");
    // Up to the last column the same for CSI 1 J.
    let mut p = parser(4);
    p.process(format!("x\r\n{}P> \x1b[20G\x1b[1J", a()).as_bytes());
    assert!(!marked(&p), "CSI 1 J to the last column");
    let mut p = parser(4);
    p.process(format!("x\r\n{}P> \x1b[1J", a()).as_bytes());
    assert!(marked(&p), "CSI 1 J to column 3");
    // A line above the cursor cleared by CSI 1 J.
    let mut p = parser(4);
    p.process(format!("x\r\n{}P> \r\n\x1b[1J", a()).as_bytes());
    assert!(!marked(&p), "CSI 1 J above the cursor");
    // The whole screen.
    let mut p = parser(4);
    p.process(format!("x\r\n{}P> \x1b[2J", a()).as_bytes());
    assert!(!marked(&p), "CSI 2 J");
}

#[test]
fn a_clear_into_history_keeps_the_marks_there() {
    // With scroll-on-clear the screen goes to the history with its marks,
    // as tmux's `grid_view_clear_history` moves the lines.
    let mut p = parser(4);
    p.screen_mut().set_scroll_on_clear(true);
    p.process(format!("x\r\n{}P1> \x1b[2J\x1b[H{}P2> ", a(), a()).as_bytes());
    let history = p.screen().active_scrollback_filled();
    assert_eq!(history, 2);
    assert_eq!(prompts_up(&p, false), vec![2, 1]);
    assert_eq!(text(&mut p, 1), "P1>");
}

#[test]
fn inserted_and_deleted_lines_carry_the_marks() {
    let mut p = parser(5);
    p.process(format!("x\r\n{}P> \x1b[1;1H\x1b[L", a()).as_bytes());
    assert_eq!(p.screen().prompt_line(5, false, false), Some(2), "CSI L above");
    p.process(b"\x1b[1;1H\x1b[2M");
    assert_eq!(p.screen().prompt_line(5, false, false), Some(0), "CSI M above");
}

#[test]
fn the_alternate_screen_keeps_its_own_lines() {
    let mut p = parser(4);
    p.process(format!("x\r\n{}P> ", a()).as_bytes());
    p.process(format!("\x1b[?1049h\x1b[3;1H{}", a()).as_bytes());
    assert_eq!(p.screen().prompt_line(4, false, false), Some(2), "the alternate screen's mark");
    p.process(b"\x1b[?1049l");
    let history = p.screen().active_scrollback_filled();
    assert_eq!(p.screen().prompt_line(history + 4, false, false), Some(history + 1), "the main screen's mark is back");
    assert_eq!(prompts_up(&p, false).len(), 1);
}

#[test]
fn a_resize_keeps_the_marks() {
    let mut p = session();
    p.screen_mut().set_size(4, 10);
    assert_eq!(prompts_up(&p, false), vec![6, 4, 1]);
    p.screen_mut().set_size(6, 30);
    assert!(prompts_up(&p, false).contains(&1));
}

#[test]
fn a_full_reset_clears_the_screen_marks() {
    let mut p = parser(4);
    p.process(format!("x\r\n{}P> \x1bc", a()).as_bytes());
    assert_eq!(prompts_up(&p, false), Vec::<usize>::new());
}
