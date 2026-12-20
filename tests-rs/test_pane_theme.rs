// A pane's light or dark and the mode 2031 reports, as tmux 3.8 gives them
// (window_pane_get_theme and window_pane_send_theme_update, window.c:2795-2868
// at tag 3.8). The expectations marked "tmux 3.8" were measured in WSL with a
// pane writing `CSI ? 2031 h` and `CSI ? 996 n`.

use super::*;

const WHITE: (u8, u8, u8) = (255, 255, 255);
const BLACK: (u8, u8, u8) = (0, 0, 0);

fn host(bg: Option<(u8, u8, u8)>, dark: Option<bool>) -> HostColors {
    let mut host = HostColors::empty();
    host.bg = bg;
    host.dark = dark;
    host
}

fn screen() -> vt100::Parser {
    vt100::Parser::new(24, 80, 0)
}

#[test]
fn light_is_more_than_382_across_the_channels() {
    // colour_totheme (colour.c:347 at tag 3.8).
    assert!(rgb_is_dark((127, 127, 127)), "381 is dark");
    assert!(rgb_is_dark((128, 127, 127)), "382 is dark");
    assert!(!rgb_is_dark((128, 128, 127)), "383 is light");
    // Pure green: tmux sums the channels where luminance would say light.
    assert!(rgb_is_dark((0, 255, 0)));
    assert!(!rgb_is_dark((0xFD, 0xF6, 0xE3)), "Solarized Light base3");
    assert!(rgb_is_dark((0x0C, 0x0C, 0x0C)), "Campbell");
}

#[test]
fn a_reported_light_or_dark_wins_over_every_background() {
    assert!(is_dark(&host(Some(WHITE), Some(true)), Some(WHITE)));
    assert!(!is_dark(&host(Some(BLACK), Some(false)), Some(BLACK)));
}

#[test]
fn the_pane_background_comes_before_the_outer_one() {
    // tmux 3.8: window-style bg=white answers ?997;2n.
    assert!(!is_dark(&host(Some(BLACK), None), Some(WHITE)));
    assert!(is_dark(&host(Some(WHITE), None), Some(BLACK)));
    assert!(!is_dark(&host(Some(WHITE), None), None));
    assert!(is_dark(&host(None, None), None), "nothing known is dark, psmux's answer before");
}

#[test]
fn campbell_lets_the_pane_background_decide() {
    // No client has reported colours: the Campbell fallback holds no
    // reported light or dark, so window-style bg=white still says light.
    assert!(HostColors::campbell().dark.is_none());
    assert!(HostColors::campbell().is_dark());
    assert!(!is_dark(&HostColors::campbell(), Some(WHITE)));
}

#[test]
fn the_scheme_reply_takes_the_pane_background() {
    use crate::server::helpers::scheme_reply;
    let campbell = HostColors::campbell();
    assert_eq!(scheme_reply(&campbell, None), "\x1b[?997;1n");
    assert_eq!(scheme_reply(&campbell, Some(WHITE)), "\x1b[?997;2n");
}

#[test]
fn a_pane_without_the_mode_is_told_nothing() {
    let mut parser = screen();
    assert_eq!(update(parser.screen_mut(), &HostColors::campbell()), None);
    assert_eq!(parser.screen().last_theme(), None);
}

#[test]
fn turning_the_mode_on_is_told_nothing_then_a_move_is_told() {
    // tmux 3.8: ?2031h, then window-style white, black, black again gives
    // ?997;2n then ?997;1n.
    let campbell = HostColors::campbell();
    let mut parser = screen();
    parser.process(b"\x1b[?2031h");
    assert_eq!(update(parser.screen_mut(), &campbell), None, "taken, not told");
    assert_eq!(parser.screen().last_theme(), Some(true));
    let style = |bg| vt100::StyleColour { over: bg, under: None };
    parser.screen_mut().set_style_colours(style(None), style(Some(WHITE)));
    assert_eq!(update(parser.screen_mut(), &campbell), Some(false));
    parser.screen_mut().set_style_colours(style(None), style(Some(BLACK)));
    assert_eq!(update(parser.screen_mut(), &campbell), Some(true));
    parser.screen_mut().set_style_colours(style(None), style(Some(BLACK)));
    assert_eq!(update(parser.screen_mut(), &campbell), None, "the same again is not told");
}

#[test]
fn the_program_background_is_told_and_its_reset_too() {
    // tmux 3.8: ?2031h, OSC 11 white gives ?997;2n; OSC 111 then gives
    // ?997;1n back on a dark outer terminal.
    let campbell = HostColors::campbell();
    let mut parser = screen();
    parser.process(b"\x1b[?2031h");
    let _ = update(parser.screen_mut(), &campbell);
    parser.process(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\");
    assert_eq!(update(parser.screen_mut(), &campbell), Some(false));
    parser.process(b"\x1b]111\x1b\\");
    assert_eq!(update(parser.screen_mut(), &campbell), Some(true));
}

#[test]
fn a_new_outer_terminal_is_told_to_a_pane_with_no_background() {
    let mut parser = screen();
    parser.process(b"\x1b[?2031h");
    let _ = update(parser.screen_mut(), &HostColors::campbell());
    assert_eq!(update(parser.screen_mut(), &host(Some(WHITE), None)), Some(false));
    // A pane with its own background keeps it.
    parser.process(b"\x1b]11;rgb:0000/0000/0000\x1b\\");
    assert_eq!(update(parser.screen_mut(), &host(Some(WHITE), None)), Some(true));
    assert_eq!(update(parser.screen_mut(), &host(Some(BLACK), None)), None);
}

#[test]
fn a_scheme_reply_counts_as_told() {
    // input_report_current_theme sets last_theme (input.c:3723-3745 at tag
    // 3.8), so the report after it is not sent again.
    let mut parser = screen();
    parser.screen_mut().capture_queries(true);
    parser.process(b"\x1b[?2031h");
    let _ = update(parser.screen_mut(), &HostColors::campbell());
    parser.process(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\\x1b[?996n");
    let queries = parser.screen_mut().take_queries();
    crate::pane::note_theme(parser.screen_mut(), &queries);
    // Told with the colours the reader threads see, which other tests may
    // have published.
    let told = is_dark(&crate::types::shared_host_colors(), Some(WHITE));
    assert_eq!(parser.screen().last_theme(), Some(told));
    let mut same = crate::types::shared_host_colors();
    same.dark = Some(told);
    assert_eq!(update(parser.screen_mut(), &same), None);
}

#[test]
fn the_reports_are_the_xterm_ones() {
    assert_eq!(report(true), "\x1b[?997;1n");
    assert_eq!(report(false), "\x1b[?997;2n");
}
