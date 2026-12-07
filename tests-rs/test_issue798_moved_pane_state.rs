// #798 round 24: what a pane carries when it moves to another session of the
// shared server, the CLI's session for a moved pane, and the -CC
// %unlinked-window-* notifications. Pure parts only: no server, no ConPTY.

use super::*;
use crate::server::shared::server::{unlinked_notifications, WindowSeen};
use crate::server::shared::{pane_id_of_env, pane_session_choice, pane_session_request_id, tmux_server_pid};
use crate::types::{ControlNotification as N, PipePaneState};

fn pipe(pane_id: usize) -> PipePaneState {
    PipePaneState { pane_id, process: None, input: None, pending: None, output: None }
}

fn pipe_ids(app: &AppState) -> Vec<usize> {
    app.pipe_panes.iter().map(|p| p.pane_id).collect()
}

#[test]
fn a_moved_panes_pipe_and_clock_go_with_it_and_nothing_else_does() {
    let mut from = AppState::new("A".to_string());
    let mut to = AppState::new("B".to_string());
    from.pipe_panes = vec![pipe(1), pipe(2), pipe(3)];
    from.clock_panes = vec![2, 5];
    to.pipe_panes = vec![pipe(9)];
    carry_entries(&mut from, &mut to, &[2]);
    assert_eq!(pipe_ids(&from), vec![1, 3]);
    assert_eq!(pipe_ids(&to), vec![9, 2]);
    assert_eq!(from.clock_panes, vec![5]);
    assert_eq!(to.clock_panes, vec![2]);
    // Nothing named: nothing moves.
    carry_entries(&mut from, &mut to, &[]);
    assert_eq!(pipe_ids(&from), vec![1, 3]);
    assert_eq!(from.clock_panes, vec![5]);
    // A clock pane already listed is not listed twice.
    from.clock_panes.push(2);
    carry_entries(&mut from, &mut to, &[2]);
    assert_eq!(to.clock_panes, vec![2]);
    assert_eq!(from.clock_panes, vec![5]);
}

#[test]
fn the_pane_and_server_of_a_pane_environment_are_read() {
    assert_eq!(pane_id_of_env("%12"), Some(12));
    assert_eq!(pane_id_of_env(" %0 "), Some(0));
    assert_eq!(pane_id_of_env("12"), None);
    assert_eq!(pane_id_of_env("%x"), None);
    assert_eq!(tmux_server_pid("/tmp/psmux-4242/work,51234,0"), Some(4242));
    assert_eq!(tmux_server_pid("/tmp/psmux-4242/default,1,0"), Some(4242));
    // A -S server's $TMUX holds its own path.
    assert_eq!(tmux_server_pid("C:/sock/mine,51234,0"), None);
    assert_eq!(tmux_server_pid(""), None);
    assert_eq!(pane_session_request_id("pane-session 7"), Some(7));
    assert_eq!(pane_session_request_id("pane-session %7"), None);
    assert_eq!(pane_session_request_id("pane-session"), None);
}

#[test]
fn the_session_that_holds_the_pane_now_wins() {
    let found = Some("ns__A".to_string());
    // The pane moved from A to B: B.
    assert_eq!(pane_session_choice(Some("ns"), "B\n", found.clone()), Some("ns__B".to_string()));
    // Still in A: A, unchanged.
    assert_eq!(pane_session_choice(Some("ns"), "A\n", found.clone()), found);
    // A grouped session keeps itself when its group shows the pane.
    assert_eq!(pane_session_choice(Some("ns"), "K\nA\n", found.clone()), found);
    // The pane is gone (or the answer is empty): unchanged.
    assert_eq!(pane_session_choice(Some("ns"), "", found.clone()), found);
    // The pane's first session ended (no port, found None): the holder.
    assert_eq!(pane_session_choice(Some("ns"), "B", None), Some("ns__B".to_string()));
    // The default namespace has bare names.
    assert_eq!(pane_session_choice(None, "B", Some("A".into())), Some("B".to_string()));
}

#[test]
fn outside_a_shared_server_the_pane_session_is_left_alone() {
    let _g = crate::util::lock_test_env();
    let saved = std::env::var("TMUX_PANE").ok();
    // No TMUX_PANE (outside a pane): unchanged, nothing read.
    std::env::remove_var("TMUX_PANE");
    let ns = format!("r24panenomarker{}", std::process::id());
    let tmux = "/tmp/psmux-1/x,1,0";
    assert_eq!(crate::server::shared::cli_pane_session(Some(&ns), Some(tmux), Some("x__A".into())), Some("x__A".into()));
    // In a pane of a namespace with no live shared server (the default
    // mode): unchanged.
    std::env::set_var("TMUX_PANE", "%3");
    assert_eq!(crate::server::shared::cli_pane_session(Some(&ns), Some(tmux), Some("x__A".into())), Some("x__A".into()));
    assert_eq!(crate::server::shared::cli_pane_session(Some(&ns), Some(tmux), None), None);
    // No $TMUX: unchanged.
    assert_eq!(crate::server::shared::cli_pane_session(Some(&ns), None, None), None);
    match saved {
        Some(v) => std::env::set_var("TMUX_PANE", v),
        None => std::env::remove_var("TMUX_PANE"),
    }
}

fn seen(entries: &[(usize, &[usize], &str)]) -> WindowSeen {
    entries.iter().map(|(id, sids, name)| (*id, (sids.to_vec(), name.to_string()))).collect()
}

#[test]
fn other_sessions_hear_unlinked_window_add_close_and_rename() {
    // Sessions 1 (H) and 2 (J); J gets window @7.
    let before = seen(&[(1, &[1], "a"), (2, &[2], "b")]);
    let after = seen(&[(1, &[1], "a"), (2, &[2], "b"), (7, &[2], "c")]);
    assert!(matches!(unlinked_notifications(&before, &after, 1).as_slice(), [N::UnlinkedWindowAdd { window_id: 7 }]));
    assert!(unlinked_notifications(&before, &after, 2).is_empty(), "J hears %window-add from its own diff");
    // Renamed.
    let renamed = seen(&[(1, &[1], "a"), (2, &[2], "b"), (7, &[2], "r24ren")]);
    match unlinked_notifications(&after, &renamed, 1).as_slice() {
        [N::UnlinkedWindowRenamed { window_id: 7, name }] => assert_eq!(name, "r24ren"),
        other => panic!("{:?}", other.len()),
    }
    assert!(unlinked_notifications(&after, &renamed, 2).is_empty());
    // Closed.
    let closed = seen(&[(1, &[1], "a"), (2, &[2], "b")]);
    assert!(matches!(unlinked_notifications(&renamed, &closed, 1).as_slice(), [N::UnlinkedWindowClose { window_id: 7 }]));
    assert!(unlinked_notifications(&renamed, &closed, 2).is_empty(), "J hears %window-close from its own diff");
}

#[test]
fn a_window_that_moves_between_two_other_sessions_is_not_announced() {
    // @7 moves from session 2 to session 3: session 1 never showed it.
    let before = seen(&[(1, &[1], "a"), (7, &[2], "c")]);
    let after = seen(&[(1, &[1], "a"), (7, &[3], "c")]);
    assert!(unlinked_notifications(&before, &after, 1).is_empty());
    // The two ends hear %window-close / %window-add from their own diffs.
    assert!(unlinked_notifications(&before, &after, 2).is_empty());
    assert!(unlinked_notifications(&before, &after, 3).is_empty());
}

#[test]
fn a_group_member_shows_its_groups_windows() {
    // Sessions 1 and 2 grouped (both show @5); session 3 apart.
    let before = seen(&[(9, &[3], "z")]);
    let after = seen(&[(9, &[3], "z"), (5, &[1, 2], "g")]);
    assert!(unlinked_notifications(&before, &after, 1).is_empty());
    assert!(unlinked_notifications(&before, &after, 2).is_empty());
    assert!(matches!(unlinked_notifications(&before, &after, 3).as_slice(), [N::UnlinkedWindowAdd { window_id: 5 }]));
}

#[test]
fn a_whole_session_ending_closes_its_windows_for_the_others() {
    let before = seen(&[(1, &[1], "a"), (4, &[4], "k0"), (6, &[4], "k1")]);
    let after = seen(&[(1, &[1], "a")]);
    let got = unlinked_notifications(&before, &after, 1);
    assert_eq!(got.len(), 2);
    assert!(got.iter().all(|n| matches!(n, N::UnlinkedWindowClose { window_id: 4 | 6 })));
}

#[test]
fn the_unlinked_lines_are_tmux_wire_lines() {
    assert_eq!(crate::control::format_notification(&N::UnlinkedWindowAdd { window_id: 3 }), "%unlinked-window-add @3");
    assert_eq!(crate::control::format_notification(&N::UnlinkedWindowClose { window_id: 3 }), "%unlinked-window-close @3");
    assert_eq!(
        crate::control::format_notification(&N::UnlinkedWindowRenamed { window_id: 3, name: "x y".into() }),
        "%unlinked-window-renamed @3 x y"
    );
}

#[test]
fn nothing_is_parked_unless_the_current_window_leaves_with_a_mode() {
    let mut app = AppState::new("A".to_string());
    // No windows, no focused pane: nothing to park.
    assert!(park_if_current(&mut app, 0).is_none());
    // A window that is not the current one: nothing to park.
    app.active_idx = 0;
    assert!(park_if_current(&mut app, 1).is_none());
    // settle_parked with nothing parked leaves the state alone.
    app.mode = crate::types::Mode::ClockMode;
    settle_parked(&mut app, None);
    assert!(matches!(app.mode, crate::types::Mode::ClockMode));
}
