// Mode 2031 (theme change reports) and what marks a pane's light or dark as
// moved, tmux's MODE_THEME_UPDATES and PANE_THEMECHANGED (input.c:1984-1988,
// 2084-2090, 3141 and 3157 at tag 3.8).

use vt100_psmux as vt100;
use vt100::{StyleColour, TerminalQuery};

fn parser() -> vt100::Parser {
    let mut parser = vt100::Parser::new(24, 80, 0);
    parser.screen_mut().capture_queries(true);
    parser
}

#[test]
fn the_mode_follows_the_program() {
    let mut parser = parser();
    assert!(!parser.screen().theme_updates());
    parser.process(b"\x1b[?2031h");
    assert!(parser.screen().theme_updates());
    parser.process(b"\x1b[?2031l");
    assert!(!parser.screen().theme_updates());
    // Among other modes in one sequence, as Claude Code writes it.
    parser.process(b"\x1b[?2004;2031h");
    assert!(parser.screen().theme_updates());
    assert!(parser.screen().bracketed_paste());
}

#[test]
fn ris_turns_the_reports_off() {
    // tmux's RIS resets the modes (screen_write_reset, screen-write.c:430).
    let mut parser = parser();
    parser.process(b"\x1b[?2031h\x1bc");
    assert!(!parser.screen().theme_updates());
}

#[test]
fn turning_the_reports_on_forgets_what_was_told_and_marks_the_pane() {
    let mut parser = parser();
    parser.process(b"\x1b[?2031h");
    assert!(parser.screen_mut().take_theme_changed());
    assert!(!parser.screen_mut().take_theme_changed(), "taking the mark clears it");
    assert_eq!(parser.screen().last_theme(), None);
    parser.screen_mut().set_last_theme(false);
    assert_eq!(parser.screen().last_theme(), Some(false));
    // Off and on again: the program is told afresh.
    parser.process(b"\x1b[?2031l\x1b[?2031h");
    assert_eq!(parser.screen().last_theme(), None);
}

#[test]
fn osc_11_and_111_mark_the_pane() {
    let mut parser = parser();
    parser.process(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\");
    assert!(parser.screen_mut().take_theme_changed());
    parser.process(b"\x1b]111\x1b\\");
    assert!(parser.screen_mut().take_theme_changed());
    // The foreground has nothing to do with it.
    parser.process(b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\");
    assert!(!parser.screen_mut().take_theme_changed());
}

#[test]
fn a_new_style_background_marks_the_pane_and_the_same_one_does_not() {
    let mut parser = parser();
    let white = StyleColour { over: Some((255, 255, 255)), under: None };
    parser.screen_mut().set_style_colours(StyleColour::default(), white);
    assert!(parser.screen_mut().take_theme_changed());
    parser.screen_mut().set_style_colours(StyleColour::default(), white);
    assert!(!parser.screen_mut().take_theme_changed(), "the same background again moves nothing");
    let red = StyleColour { over: Some((255, 0, 0)), under: None };
    parser.screen_mut().set_style_colours(red, white);
    assert!(!parser.screen_mut().take_theme_changed(), "a new foreground moves nothing");
}

#[test]
fn turning_the_program_colours_off_marks_a_pane_that_had_a_background() {
    let mut parser = parser();
    parser.screen_mut().set_program_default_colours_enabled(false);
    assert!(!parser.screen_mut().take_theme_changed());
    parser.screen_mut().set_program_default_colours_enabled(true);
    parser.process(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\");
    let _ = parser.screen_mut().take_theme_changed();
    parser.screen_mut().set_program_default_colours_enabled(false);
    assert!(parser.screen_mut().take_theme_changed());
}

#[test]
fn the_scheme_query_carries_the_background_where_it_was_asked() {
    let mut parser = parser();
    parser.process(b"\x1b[?996n\x1b]11;rgb:ffff/ffff/ffff\x1b\\\x1b[?996n\x1b]111\x1b\\\x1b[?996n");
    assert_eq!(
        parser.screen_mut().take_queries(),
        vec![
            TerminalQuery::ColourScheme { background: None },
            TerminalQuery::ColourScheme { background: Some((255, 255, 255)) },
            TerminalQuery::ColourScheme { background: None },
        ]
    );
}

#[test]
fn the_scheme_query_takes_the_styles_background() {
    let mut parser = parser();
    let white = StyleColour { over: Some((255, 255, 255)), under: None };
    parser.screen_mut().set_style_colours(StyleColour::default(), white);
    parser.process(b"\x1b[?996n");
    assert_eq!(
        parser.screen_mut().take_queries(),
        vec![TerminalQuery::ColourScheme { background: Some((255, 255, 255)) }]
    );
}
