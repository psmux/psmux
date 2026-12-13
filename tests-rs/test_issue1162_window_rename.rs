// Issue #1162: window names that changed when they should not, or did not
// change back.
//
// 1. allow-rename defaulted to on, and psmux's allow-rename takes the pane's
//    OSC title (what SetConsoleTitle sends through ConPTY). So with
//    automatic-rename off the tab still became "C:\Program Files\...\pwsh.exe"
//    or Far's title. tmux's default is off (options-table.c).
// 2. The rename ran only when a client asked for a frame, and a check inside
//    the one second throttle was skipped with nothing to run it later. A
//    program that drew once and waited kept the old name until the next key.
//    tmux queues a timer for the skipped check (names.c name_time_callback);
//    `window_name_check_pending` lets the server's one second tick do it.
//
// The process table side (which program is in front) needs a real child and
// is covered end to end by tests/test_issue1162_window_rename.ps1.

use std::time::{Duration, Instant};

use crate::types::AppState;

fn app_with_pane() -> AppState {
    crate::copy_mode::test_copy_mode_snapshot::app_with_pane()
}

fn ago(ms: u64) -> Instant {
    Instant::now().checked_sub(Duration::from_millis(ms)).expect("monotonic clock far enough from boot")
}

/// Output at `out_ms` ago, last name check at `check_ms` ago.
fn set_times(app: &mut AppState, out_ms: u64, check_ms: u64) {
    let win = &mut app.windows[0];
    win.last_output_time = ago(out_ms);
    let p = crate::tree::active_pane_mut(&mut win.root, &win.active_path).expect("pane");
    p.last_title_check = ago(check_ms);
}

fn feed(app: &AppState, bytes: &[u8]) {
    let term = crate::copy_mode::test_copy_mode_snapshot::view_term(app);
    term.lock().unwrap().process(bytes);
}

#[test]
fn allow_rename_defaults_off_like_tmux() {
    assert!(!AppState::new("x".to_string()).allow_rename);
}

#[test]
fn output_after_the_check_is_owed_once_the_throttle_passed() {
    let mut app = app_with_pane();
    app.automatic_rename = true;
    // nvim drew 1.2 s ago, 0.3 s after the last check: that check missed it.
    set_times(&mut app, 1200, 1500);
    assert!(super::window_name_check_pending(&app));
}

#[test]
fn output_inside_the_throttle_waits() {
    let mut app = app_with_pane();
    app.automatic_rename = true;
    set_times(&mut app, 100, 300);
    assert!(!super::window_name_check_pending(&app), "not yet: the throttle has 700 ms left");
    // The same output, a second later, is owed: nothing else would run it.
    set_times(&mut app, 1100, 1300);
    assert!(super::window_name_check_pending(&app));
}

#[test]
fn no_output_since_the_check_is_not_owed() {
    let mut app = app_with_pane();
    app.automatic_rename = true;
    set_times(&mut app, 5000, 2000);
    assert!(!super::window_name_check_pending(&app));
}

#[test]
fn nothing_owed_when_the_window_cannot_be_renamed() {
    let mut app = app_with_pane();
    set_times(&mut app, 1200, 1500);
    app.automatic_rename = false;
    app.allow_rename = false;
    assert!(!super::window_name_check_pending(&app), "automatic-rename off and allow-rename off");
    app.allow_rename = true;
    assert!(super::window_name_check_pending(&app), "allow-rename alone still checks");
    app.automatic_rename = true;
    app.windows[0].manual_rename = true;
    assert!(!super::window_name_check_pending(&app), "a manual rename stops the loop");
    app.windows[0].manual_rename = false;
    crate::copy_mode::enter_copy_mode(&mut app);
    assert!(!super::window_name_check_pending(&app), "the rename loop skips copy mode");
}

#[test]
fn a_console_title_does_not_rename_with_both_options_off() {
    // Case 1 and 6 of the issue: pwsh's own console title, and Far's.
    let mut app = app_with_pane();
    app.automatic_rename = false;
    app.windows[0].name = "pwsh".to_string();
    feed(&app, b"\x1b]0;Administrator: C:\\Program Files\\PowerShell\\7\\pwsh.exe\x07");
    set_times(&mut app, 1200, 1500);
    assert!(!crate::server::auto_rename_windows(&mut app));
    assert_eq!(app.windows[0].name, "pwsh");
}

#[test]
fn allow_rename_on_still_takes_the_title() {
    // What a user who turns allow-rename on gets: unchanged by #1162.
    let mut app = app_with_pane();
    app.automatic_rename = false;
    app.allow_rename = true;
    app.windows[0].name = "pwsh".to_string();
    feed(&app, b"\x1b]0;Far Title\x07");
    set_times(&mut app, 1200, 1500);
    assert!(crate::server::auto_rename_windows(&mut app));
    assert_eq!(app.windows[0].name, "Far Title");
}

#[test]
fn output_the_activity_check_has_not_seen_counts() {
    // last_output_time only moves when check_window_activity runs, up to a
    // second late. New pane data (its data version) must count on its own.
    let mut app = app_with_pane();
    app.automatic_rename = true;
    set_times(&mut app, 5000, 1500);
    app.windows[0].last_seen_version = super::window_data_version(&app.windows[0]);
    assert!(!super::window_name_check_pending(&app), "nothing new yet");
    {
        let win = &app.windows[0];
        let p = crate::tree::active_pane(&win.root, &win.active_path).expect("pane");
        p.data_version.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    assert!(super::window_name_check_pending(&app), "the pane printed since the last check");
}
