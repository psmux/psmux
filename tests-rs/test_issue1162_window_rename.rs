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

#[test]
fn a_check_counts_from_the_table_it_read() {
    // The render path served a table from 600 ms ago, before nvim started:
    // the check is dated then, so output since then keeps it owed.
    let now = Instant::now();
    let at = now.checked_sub(Duration::from_millis(600)).unwrap();
    assert_eq!(super::name_check_dated_by_table(now, Some(at)), at);
    // A fresh walk (no cached table) is now.
    assert_eq!(super::name_check_dated_by_table(now, None), now);
    // A table older than 900 ms is clamped, so a stale table retries every
    // 100 ms at most instead of every loop iteration.
    let old = now.checked_sub(Duration::from_millis(5000)).unwrap();
    let dated = super::name_check_dated_by_table(now, Some(old));
    assert_eq!(now.duration_since(dated), Duration::from_millis(900));
    // A table from the future (clock edge) is never later than now.
    assert_eq!(super::name_check_dated_by_table(now, Some(now + Duration::from_millis(5))), now);
}

#[test]
fn a_check_made_on_a_stale_table_stays_owed() {
    // Output 300 ms ago; the check just ran but read a table from 950 ms
    // ago, so it is dated 900 ms ago and is due again 100 ms from now,
    // and still sees the output as newer than the check.
    let mut app = app_with_pane();
    app.automatic_rename = true;
    let now = Instant::now();
    let dated = super::name_check_dated_by_table(now, now.checked_sub(Duration::from_millis(950)));
    {
        let win = &mut app.windows[0];
        win.last_output_time = ago(300);
        win.last_seen_version = super::window_data_version(win);
        let p = crate::tree::active_pane_mut(&mut win.root, &win.active_path).unwrap();
        p.last_title_check = dated;
    }
    assert!(app.windows[0].last_output_time > dated, "the output is newer than the table");
    std::thread::sleep(Duration::from_millis(150));
    assert!(super::window_name_check_pending(&app), "owed again once 1 s from the table has passed");
}

/// The check of `auto_rename_windows` without the lookup: dated by the table
/// taken `table_ms` ago, for output `out_ms` ago.
fn check_on_table(app: &mut AppState, out_ms: u64, table_ms: u64) {
    let now = Instant::now();
    let table_at = now.checked_sub(Duration::from_millis(table_ms));
    let mut stale = std::mem::take(&mut app.name_check_stale);
    let win = &mut app.windows[0];
    win.last_output_time = now.checked_sub(Duration::from_millis(out_ms)).unwrap();
    win.last_seen_version = super::window_data_version(win);
    let out = win.last_output_time;
    let p = crate::tree::active_pane_mut(&mut win.root, &win.active_path).unwrap();
    p.last_title_check = super::name_check_dated_by_table(now, table_at);
    super::note_name_check_table(&mut stale, p.id, table_at, out);
    app.name_check_stale = stale;
}

#[test]
fn a_quick_program_after_the_previous_check_is_not_lost() {
    // #1192, the times of a recorded run: table at 3502 ms, output at 3582,
    // check at 4512 on that table. The 900 ms floor dates the check 3611,
    // after the output, so only the table's age says it is owed.
    let mut app = app_with_pane();
    app.automatic_rename = true;
    check_on_table(&mut app, 930, 1010);
    let checked = crate::tree::active_pane(&app.windows[0].root, &app.windows[0].active_path).unwrap().last_title_check;
    assert!(app.windows[0].last_output_time < checked, "the floor put the check after the output");
    assert!(!super::window_name_check_pending(&app), "not before the throttle");
    std::thread::sleep(Duration::from_millis(150));
    assert!(super::window_name_check_pending(&app), "the table was older than the output");

    // The retry reads the refreshed table: settled, and nothing more is owed.
    check_on_table(&mut app, 1080, 90);
    set_times(&mut app, 3000, 2000);
    assert!(!super::window_name_check_pending(&app), "a newer table settles it");
}

#[test]
fn a_quiet_window_on_an_old_table_owes_nothing() {
    // Output older than the table: no check, no process table walk, however
    // old both are.
    let mut app = app_with_pane();
    app.automatic_rename = true;
    check_on_table(&mut app, 60_000, 30_000);
    set_times(&mut app, 60_000, 5_000);
    assert!(!super::window_name_check_pending(&app));
}

#[test]
fn back_to_the_shell_after_the_program_exits() {
    // Case 2 of the issue: nvim, then exit nvim. tmux shows the shell again.
    let mut set = std::collections::HashSet::new();
    let a = super::auto_rename_answer(&mut set, 7, Some("nvim".into()), || panic!("not asked while a child runs"));
    assert_eq!(a.as_deref(), Some("nvim"));
    let b = super::auto_rename_answer(&mut set, 7, None, || Some("pwsh".into()));
    assert_eq!(b.as_deref(), Some("pwsh"), "the child is gone, the shell is in front");
    // Already back: further checks with no child leave the name alone.
    let c = super::auto_rename_answer(&mut set, 7, None, || panic!("not asked again"));
    assert_eq!(c, None);
}

#[test]
fn no_child_yet_keeps_the_name_issue_229() {
    // `new-session ping`: before ping's process appears there is no child,
    // and the window must keep "ping" instead of flashing to the shell.
    let mut set = std::collections::HashSet::new();
    let a = super::auto_rename_answer(&mut set, 3, None, || panic!("never asked: no child name to undo"));
    assert_eq!(a, None);
}

#[test]
fn panes_are_tracked_separately() {
    let mut set = std::collections::HashSet::new();
    super::auto_rename_answer(&mut set, 1, Some("nvim".into()), || None);
    assert_eq!(super::auto_rename_answer(&mut set, 2, None, || panic!("pane 2 never had a child name")), None);
    assert_eq!(super::auto_rename_answer(&mut set, 1, None, || Some("pwsh".into())).as_deref(), Some("pwsh"));
}

#[test]
fn printed_since_counts_seen_and_unseen_output() {
    // The same question a one shot `#{pane_current_path}` asks of the process
    // table it is about to reuse.
    let mut app = app_with_pane();
    let win = &mut app.windows[0];
    win.last_seen_version = super::window_data_version(win);
    win.last_output_time = ago(300);
    assert!(super::window_printed_since(win, ago(500)));
    assert!(!super::window_printed_since(win, ago(100)));
    // Printed, and the activity check has not run yet: it has no time.
    win.last_seen_version = win.last_seen_version.wrapping_add(1);
    assert!(super::window_printed_since(win, ago(100)));
}
