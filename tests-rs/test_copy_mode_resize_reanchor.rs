// Issue: a pane resize while in copy mode stranded the view at the top.
//
// Live reproduction (phone client, on-screen keyboard toggling the pane
// height): mode=1, scroll=3771 of hist=4359 -> the resize dropped retained
// history to 508 while the offset went to 4390, and the view settled at
// scroll == history_size, i.e. line 1, until the user pressed Esc.
//
// `copy_scroll_offset` counts lines above the live bottom, so a trim of N
// retained lines must shift it down by N to keep showing the same content.


#[test]
fn no_trim_keeps_the_offset() {
    assert_eq!(crate::copy_mode::offset_after_trim(10, 100, 100), 10);
    assert_eq!(crate::copy_mode::offset_after_trim(10, 100, 200), 10);
}

#[test]
fn a_trim_shifts_the_offset_by_the_dropped_lines() {
    // 100 -> 90 retained lines: 10 lines dropped off the old end, so an offset
    // of 30 now sits 20 lines above the bottom and shows the same content.
    assert_eq!(crate::copy_mode::offset_after_trim(30, 100, 90), 20);
}

#[test]
fn a_trim_below_the_offset_clamps_to_the_live_bottom() {
    assert_eq!(crate::copy_mode::offset_after_trim(5, 100, 2), 0);
}

#[test]
fn an_offset_beyond_the_old_history_lands_on_the_oldest_retained_line() {
    // The resize happened while the offset already pointed past the retained
    // history (the live case). tmux's window_copy_resize pre-clamps `oy` to
    // the history size and re-derives it after the reflow, so the view lands
    // on the top of what is retained and copy mode stays up. psmux does the
    // same: the offset clamps to the retained depth, it never leaves copy
    // mode on a resize.
    assert_eq!(crate::copy_mode::offset_after_trim(4390, 4366, 508), 508);
    assert_eq!(crate::copy_mode::offset_after_trim(150, 100, 10), 10);
}

#[test]
fn landing_exactly_on_the_top_of_the_new_history_is_still_valid() {
    assert_eq!(crate::copy_mode::offset_after_trim(100, 100, 40), 40);
}

/// The whole re-anchor, through the real function on a real pane: a resize
/// that trims history past the view must leave the pane IN copy mode, on the
/// oldest retained line, as tmux does. (The pre parity behaviour dropped out
/// of copy mode instead.)
#[test]
fn reanchor_after_resize_never_leaves_copy_mode() {
    let mut app = crate::copy_mode::test_copy_mode_snapshot::app_with_pane();
    let live = crate::copy_mode::test_copy_mode_snapshot::view_term(&app);
    crate::copy_mode::test_copy_mode_snapshot::feed(&live, "line", 0, 300);
    crate::copy_mode::enter_copy_mode(&mut app);
    assert!(matches!(app.mode, crate::types::Mode::CopyMode));
    // Pretend the view sat far beyond what the pane retains after a trim.
    let filled_before = 4366usize;
    app.copy_scroll_offset = 4390;
    crate::copy_mode::reanchor_after_resize(&mut app, 4390, filled_before);
    assert!(
        matches!(app.mode, crate::types::Mode::CopyMode),
        "a resize must never leave copy mode (tmux window_copy_resize)"
    );
    let filled_after = crate::copy_mode::test_copy_mode_snapshot::filled(
        &crate::copy_mode::test_copy_mode_snapshot::view_term(&app),
    );
    assert_eq!(
        app.copy_scroll_offset, filled_after,
        "the view lands on the oldest retained line"
    );
}

// Issue #1240: a pane that gets shorter moves rows from its screen to its
// history. Copy mode counts from the bottom, so without a shift the view, the
// selection and the mark would all land on later lines.

/// The text of the rows the focused pane shows.
fn view_rows(app: &crate::types::AppState) -> Vec<String> {
    let term = crate::copy_mode::test_copy_mode_snapshot::view_term(app);
    let parser = term.lock().unwrap();
    parser.screen().rows(0, 80).map(|r| r.trim_end().to_string()).collect()
}

fn resize_to(app: &mut crate::types::AppState, rows: u16) {
    let area = ratatui::layout::Rect { x: 0, y: 0, width: 80, height: rows };
    crate::tree::resize_window_panes(app, 0, area);
}

/// Copy mode on "line 0" to "line 99" in 24 rows, scrolled up by 30: the top
/// row shows "line 47".
fn scrolled_copy_mode(history_limit: usize) -> crate::types::AppState {
    use crate::copy_mode::test_copy_mode_snapshot as fixture;
    let mut app = fixture::app_with_pane();
    let live = fixture::view_term(&app);
    live.lock().unwrap().screen_mut().set_scrollback_len(history_limit);
    fixture::feed(&live, "line", 0, 100);
    crate::copy_mode::enter_copy_mode(&mut app);
    crate::copy_mode::scroll_copy_up(&mut app, 30);
    assert_eq!(app.copy_scroll_offset, 30);
    assert_eq!(view_rows(&app)[0], "line 47");
    app
}

#[test]
fn a_shorter_pane_keeps_the_view_the_selection_and_the_mark_on_their_lines() {
    // With a full history too: the snapshot must not drop lines being read.
    for history_limit in [1000, 77] {
        let mut app = scrolled_copy_mode(history_limit);
        app.copy_pos = Some((2, 0));
        crate::copy_mode::select_line(&mut app);
        app.copy_mark = Some((app.copy_scroll_offset, 3, 0));
        app.copy_pos = Some((4, 0));

        resize_to(&mut app, 14);
        assert_eq!(view_rows(&app)[0], "line 47", "limit {history_limit}");
        assert_eq!(app.copy_scroll_offset, 40);
        assert_eq!(app.copy_pos, Some((4, 0)));
        assert_eq!((app.copy_anchor, app.copy_anchor_scroll_offset), (Some((2, 0)), 40));
        assert_eq!(app.copy_mark, Some((40, 3, 0)));
    }
}

#[test]
fn a_shorter_pane_keeps_the_line_of_a_cursor_on_the_last_row() {
    let mut app = scrolled_copy_mode(1000);
    app.copy_pos = Some((23, 0));
    resize_to(&mut app, 14);
    assert_eq!(app.copy_pos, Some((13, 0)));
    assert_eq!(view_rows(&app)[13], "line 70");

    // At the live bottom the view stays there.
    let mut app = scrolled_copy_mode(1000);
    crate::copy_mode::scroll_to_bottom(&mut app);
    let bottom = view_rows(&app);
    resize_to(&mut app, 14);
    assert_eq!(app.copy_scroll_offset, 0);
    assert_eq!(view_rows(&app)[..], bottom[10..]);
}

#[test]
fn a_shorter_pane_without_focus_keeps_its_place_in_copy_mode_too() {
    let mut app = scrolled_copy_mode(1000);
    app.copy_pos = Some((2, 0));
    crate::copy_mode::save_copy_state_to_pane(&mut app);
    app.mode = crate::types::Mode::Passthrough;
    resize_to(&mut app, 14);
    crate::copy_mode::restore_copy_state_from_pane(&mut app);
    assert_eq!(app.copy_scroll_offset, 40);
}
