// Issue #1161: `copy-mode -e` passed validation and then did nothing, so
// paging back down to the bottom stayed in copy mode.
//
// tmux keeps `scroll_exit` on the mode entry (window-copy.c
// `window_copy_init` reads `-e`). page-down and halfpage-down
// (`window_copy_pagedown1`) and scroll-down (`window_copy_cmd_scroll_down`)
// cancel the mode when the view is at the bottom (`oy == 0`) with no
// selection. cursor-down never does. `copy-mode -d` pages down and exits on
// its own `-e`. The scroll-exit-on/off/toggle commands change the flag later.
//
// The same steps through a real server and keys are in
// tests/test_issue1161_copy_mode_e.ps1.

use super::*;
use crate::types::AppState;

/// One pane with 200 lines of history behind a 24 row screen.
fn app_with_history() -> AppState {
    let app = super::test_copy_mode_snapshot::app_with_pane();
    let term = super::test_copy_mode_snapshot::view_term(&app);
    super::test_copy_mode_snapshot::feed(&term, "line", 0, 200);
    app
}

fn flags(args: &[&str]) -> CopyModeFlags {
    CopyModeFlags::parse(args)
}

#[test]
fn parse_reads_e_and_d_in_clusters() {
    let f = flags(&["-eu"]);
    assert!(f.scroll_exit && f.page_up, "-eu is -e and -u: {f:?}");
    let f = flags(&["-e", "-t", "demo"]);
    assert!(f.scroll_exit && !f.page_up);
    let f = flags(&["-ed"]);
    assert!(f.scroll_exit && f.page_down);
    // A target value is never read as flags.
    assert!(!flags(&["-t", "-e"]).scroll_exit);
    assert!(!flags(&["-u"]).scroll_exit, "no -e, no scroll exit");
}

#[test]
fn copy_mode_e_alone_is_not_the_bare_action() {
    // The key binding path keeps the whole command line for any flag that
    // changes what the command does; a bare Action::CopyMode would drop -e.
    assert_ne!(flags(&["-e"]), CopyModeFlags::default());
}

#[test]
fn page_down_to_the_bottom_leaves_with_e() {
    // The reporter's steps: copy-mode -eu, NPage.
    let mut app = app_with_history();
    run_copy_mode_command(&mut app, flags(&["-eu"]));
    assert!(in_copy_mode(&app));
    assert!(app.copy_scroll_offset > 0, "-u paged up");
    assert!(app.copy_scroll_exit);
    page_scroll(&mut app, false, false);
    assert!(!in_copy_mode(&app), "page-down reaching the bottom leaves copy mode");
    assert_eq!(app.copy_scroll_offset, 0);
}

#[test]
fn page_down_without_e_stays_at_the_bottom() {
    let mut app = app_with_history();
    run_copy_mode_command(&mut app, flags(&["-u"]));
    page_scroll(&mut app, false, false);
    page_scroll(&mut app, false, false);
    assert!(in_copy_mode(&app), "without -e the mode stays");
    assert_eq!(app.copy_scroll_offset, 0);
}

#[test]
fn halfpage_down_leaves_only_once_at_the_bottom() {
    let mut app = app_with_history();
    run_copy_mode_command(&mut app, flags(&["-eu"]));
    page_scroll(&mut app, false, true);
    assert!(in_copy_mode(&app), "half a page down is not the bottom yet");
    assert!(app.copy_scroll_offset > 0);
    page_scroll(&mut app, false, true);
    assert!(!in_copy_mode(&app), "the second half page reaches the bottom");
}

#[test]
fn scroll_down_leaves_on_reaching_the_bottom() {
    let mut app = app_with_history();
    run_copy_mode_command(&mut app, flags(&["-e"]));
    scroll_copy_up(&mut app, 3);
    assert_eq!(app.copy_scroll_offset, 3);
    scroll_copy_down(&mut app, 1);
    scroll_copy_down(&mut app, 1);
    assert!(in_copy_mode(&app));
    assert_eq!(app.copy_scroll_offset, 1);
    scroll_copy_down(&mut app, 1);
    assert!(!in_copy_mode(&app), "scroll-down reaching the bottom leaves");
    // A repeat after the exit does nothing (send -X -N 5 scroll-down).
    scroll_copy_down(&mut app, 1);
    page_scroll(&mut app, false, false);
    assert!(!in_copy_mode(&app));
}

#[test]
fn scroll_down_already_at_the_bottom_leaves() {
    // window_copy_cmd_scroll_down returns CANCEL at oy == 0 before moving.
    let mut app = app_with_history();
    run_copy_mode_command(&mut app, flags(&["-e"]));
    assert!(in_copy_mode(&app), "-e alone does not leave");
    scroll_copy_down(&mut app, 1);
    assert!(!in_copy_mode(&app));
}

#[test]
fn cursor_down_never_leaves() {
    // tmux's cursor-down has no scroll_exit check.
    let mut app = app_with_history();
    run_copy_mode_command(&mut app, flags(&["-e"]));
    scroll_copy_up(&mut app, 2);
    for _ in 0..40 {
        move_copy_cursor(&mut app, 0, 1);
    }
    assert_eq!(app.copy_scroll_offset, 0, "the cursor walked the view to the bottom");
    assert!(in_copy_mode(&app), "cursor-down does not exit");
}

#[test]
fn a_selection_keeps_the_mode() {
    let mut app = app_with_history();
    run_copy_mode_command(&mut app, flags(&["-eu"]));
    app.copy_anchor = app.copy_pos;
    page_scroll(&mut app, false, false);
    page_scroll(&mut app, false, false);
    assert_eq!(app.copy_scroll_offset, 0);
    assert!(in_copy_mode(&app), "tmux needs sel == NULL to exit");
}

#[test]
fn e_on_a_pane_already_in_copy_mode_changes_nothing() {
    // window_copy_init does not run again for a pane already in the mode.
    let mut app = app_with_history();
    run_copy_mode_command(&mut app, flags(&["-u"]));
    run_copy_mode_command(&mut app, flags(&["-e"]));
    assert!(!app.copy_scroll_exit);
    page_scroll(&mut app, false, false);
    assert!(in_copy_mode(&app));
}

#[test]
fn a_later_plain_entry_does_not_inherit_e() {
    let mut app = app_with_history();
    run_copy_mode_command(&mut app, flags(&["-e"]));
    exit_copy_mode(&mut app);
    run_copy_mode_command(&mut app, flags(&["-u"]));
    assert!(!app.copy_scroll_exit, "scroll_exit belongs to the entry that set it");
}

#[test]
fn the_flag_is_saved_on_the_pane() {
    let mut app = app_with_history();
    run_copy_mode_command(&mut app, flags(&["-e"]));
    let parked = super::test_copy_mode_snapshot::pane_of(&app)
        .and_then(|p| p.copy_state.as_ref().map(|s| s.scroll_exit));
    assert_eq!(parked, Some(true));
    app.copy_scroll_exit = false;
    restore_copy_state_from_pane(&mut app);
    assert!(app.copy_scroll_exit, "a pane switch back restores it");
}

#[test]
fn scroll_exit_commands_set_clear_and_toggle() {
    let mut app = app_with_history();
    run_copy_mode_command(&mut app, flags(&["-u"]));
    set_scroll_exit(&mut app, Some(true));
    assert!(app.copy_scroll_exit);
    set_scroll_exit(&mut app, None);
    assert!(!app.copy_scroll_exit);
    set_scroll_exit(&mut app, None);
    assert!(app.copy_scroll_exit);
    page_scroll(&mut app, false, false);
    assert!(!in_copy_mode(&app), "scroll-exit-on then page-down to the bottom leaves");
}

#[test]
fn copy_mode_d_pages_down_and_exits_on_its_own_e() {
    let mut app = app_with_history();
    run_copy_mode_command(&mut app, flags(&["-u"]));
    // Mode created without -e: a later `copy-mode -ed` exits on its own -e.
    run_copy_mode_command(&mut app, flags(&["-ed"]));
    assert!(!in_copy_mode(&app));

    let mut app = app_with_history();
    run_copy_mode_command(&mut app, flags(&["-eu"]));
    // The mode has -e but this `copy-mode -d` does not: tmux passes the
    // command's args, so it stays.
    run_copy_mode_command(&mut app, flags(&["-d"]));
    assert!(in_copy_mode(&app));
    assert_eq!(app.copy_scroll_offset, 0);
}
