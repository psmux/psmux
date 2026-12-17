// #798 stage 2 (round 23): moves between two sessions of the shared server
// (src/server/shared/across.rs). The window moves between two AppStates;
// these tests drive the pure parts on mock sessions: no server, no ConPTY.

use super::*;
use crate::types::{LayoutKind, Node};

fn make_window(name: &str, id: usize) -> Window {
    Window {
        root: Node::Split { kind: LayoutKind::Horizontal, sizes: vec![], children: vec![] },
        active_path: vec![],
        name: name.to_string(),
        id,
        area: ratatui::layout::Rect::new(0, 0, 120, 30),
        window_size: None,
        window_options: Default::default(),
        activity_flag: false,
        bell_flag: false,
        silence_flag: false,
        last_output_time: std::time::Instant::now(),
        last_seen_version: 0,
        manual_rename: false,
        layout_index: 0,
        pane_mru: vec![],
        zoom_saved: None,
        linked_from: None,
        floating: Vec::new(),
        floating_focus: None,
    }
}

/// A session with windows `(display index, id)`, in index order.
fn session(name: &str, wins: &[(usize, usize)]) -> AppState {
    let mut app = AppState::new(name.to_string());
    for (idx, id) in wins {
        app.windows.push(make_window(&format!("w{}", id), *id));
        app.window_indices.push(*idx);
    }
    app.active_idx = 0;
    app.last_window_idx = NO_LAST_WINDOW;
    app
}

fn ids(app: &AppState) -> Vec<(usize, usize)> {
    app.windows.iter().enumerate().map(|(p, w)| (app.win_display_index(p), w.id)).collect()
}

#[test]
fn every_cross_session_move_is_recognised_with_its_raw_ends() {
    let (tx, _rx) = mpsc::channel::<Result<(), String>>();
    let mv = CtrlReq::MoveWindow {
        src: Some("A:1".into()), dst: Some("B:5".into()), detach: false, kill: false, renumber: false,
        after: false, before: false, resp: tx.clone(),
    };
    assert_eq!(ends(&mv), Some((Kind::MoveWindow, Some("A:1".into()), Some("B:5".into()))));
    let renumber = CtrlReq::MoveWindow {
        src: None, dst: Some("B:".into()), detach: false, kill: false, renumber: true,
        after: false, before: false, resp: tx.clone(),
    };
    assert_eq!(ends(&renumber), None, "move-window -r renumbers one session");
    let sw = CtrlReq::SwapWindow { src: None, dst: "B:0".into(), detach: true, resp: tx.clone() };
    assert_eq!(ends(&sw), Some((Kind::SwapWindow, None, Some("B:0".into()))));
    let sp = CtrlReq::SwapPaneSrcDst { src: Some("%3".into()), dst: "B:0.0".into(), detach: false, resp: tx.clone() };
    assert_eq!(ends(&sp), Some((Kind::SwapPane, Some("%3".into()), Some("B:0.0".into()))));
    let jp = CtrlReq::JoinPane {
        src_raw: Some("A:0.1".into()), src: Default::default(), dst: Default::default(), horizontal: false,
        detach: false, before: false, resp: tx, same_window: true, size: None,
    };
    assert_eq!(ends(&jp), Some((Kind::JoinPane { same_window: true }, Some("A:0.1".into()), None)));
    assert_eq!(Kind::JoinPane { same_window: true }.name(), "move-pane");
    assert_eq!(Kind::JoinPane { same_window: false }.name(), "join-pane");
    assert!(Kind::BreakPane.moves_a_pane() && !Kind::SwapWindow.moves_a_pane());
    assert_eq!(ends(&CtrlReq::KillSession), None);
}

#[test]
fn a_spec_is_read_in_the_session_it_names() {
    assert_eq!(local_spec("B:1.2"), ":1.2");
    assert_eq!(local_spec("=B:1"), ":1");
    assert_eq!(local_spec("B:"), ":");
    assert_eq!(local_spec("$2"), ":");
    assert_eq!(local_spec("$2:0"), ":0");
    assert_eq!(local_spec(":3"), ":3");
    assert_eq!(local_spec("%4"), "%4");
    assert_eq!(local_spec("@4"), "@4");
    assert!(names_no_window(":") && names_no_window("") && !names_no_window(":0"));
}

#[test]
fn a_destination_naming_no_window_takes_the_first_free_index() {
    let b = session("B", &[(0, 1), (1, 2), (3, 3)]);
    assert_eq!(first_free_index(&b), 2);
    let mut b = session("B", &[(1, 1), (2, 2)]);
    b.window_base_index = 1;
    assert_eq!(first_free_index(&b), 3);
}

#[test]
fn a_lend_and_its_return_leave_both_sessions_exactly_as_they_were() {
    let mut a = session("A", &[(0, 1), (1, 2), (2, 3)]);
    a.active_idx = 1;
    a.last_window_idx = 2;
    let mut b = session("B", &[(0, 7), (4, 8)]);
    b.active_idx = 1;
    b.control_windows_seen = Some(crate::control::window_snapshot(&b));
    let (w, taken) = take(&mut a, 1).expect("window 1");
    assert_eq!(w.id, 2);
    let lent_at = lend_in(&mut b, w);
    assert_eq!(lent_at, 5, "past every window home has");
    assert_eq!(ids(&b), vec![(0, 7), (4, 8), (5, 2)]);
    assert!(b.control_windows_seen.as_ref().unwrap().ids.contains(&2), "the lend is not announced");
    let back = unlend_id(&mut b, 2, Some(2), 1, NO_LAST_WINDOW).expect("returns");
    assert_eq!(ids(&b), vec![(0, 7), (4, 8)]);
    assert_eq!(b.active_idx, 1);
    assert!(!b.control_windows_seen.as_ref().unwrap().ids.contains(&2));
    put_back(&mut a, &taken, back, false);
    assert_eq!(ids(&a), vec![(0, 1), (1, 2), (2, 3)]);
    assert_eq!((a.active_idx, a.last_window_idx), (1, 2));
}

#[test]
fn a_moved_window_leaves_away_like_tmux_session_detach() {
    // current window moved: the last window becomes current
    let mut a = session("A", &[(0, 1), (1, 2), (2, 3)]);
    a.active_idx = 1;
    a.last_window_idx = 2;
    let (_w, taken) = take(&mut a, 1).unwrap();
    assert!(settle_loss(&mut a, &taken, true));
    assert_eq!(ids(&a), vec![(0, 1), (2, 3)], "renumber-windows off keeps the gap");
    assert_eq!((a.active_idx, a.last_window_idx), (1, NO_LAST_WINDOW));

    // no last window: the previous one
    let mut a = session("A", &[(0, 1), (1, 2), (2, 3)]);
    a.active_idx = 2;
    let (_w, taken) = take(&mut a, 2).unwrap();
    assert!(settle_loss(&mut a, &taken, true));
    assert_eq!(a.active_idx, 1);

    // the first window, no last: the next one
    let mut a = session("A", &[(0, 1), (1, 2)]);
    let (_w, taken) = take(&mut a, 0).unwrap();
    assert!(settle_loss(&mut a, &taken, true));
    assert_eq!((ids(&a), a.active_idx), (vec![(1, 2)], 0));

    // another window moved: the current one stays current
    let mut a = session("A", &[(0, 1), (1, 2), (2, 3)]);
    a.active_idx = 2;
    a.last_window_idx = 0;
    let (_w, taken) = take(&mut a, 1).unwrap();
    assert!(settle_loss(&mut a, &taken, true));
    assert_eq!((a.active_idx, a.last_window_idx), (1, 0));
    assert_eq!(a.windows[a.active_idx].id, 3);
}

#[test]
fn renumber_windows_follows_tmux_move_window_rule() {
    let mut a = session("A", &[(0, 1), (1, 2), (2, 3)]);
    a.renumber_windows = true;
    let (_w, taken) = take(&mut a, 0).unwrap();
    assert!(settle_loss(&mut a, &taken, true));
    assert_eq!(ids(&a), vec![(0, 2), (1, 3)]);
    // move-window with -s: tmux renumbers the source only without -s
    let mut a = session("A", &[(0, 1), (1, 2), (2, 3)]);
    a.renumber_windows = true;
    let (_w, taken) = take(&mut a, 0).unwrap();
    assert!(settle_loss(&mut a, &taken, false));
    assert_eq!(ids(&a), vec![(1, 2), (2, 3)]);
    assert!(a.renumber_windows, "the option itself is unchanged");
}

#[test]
fn the_last_window_leaving_ends_the_session() {
    let mut a = session("A", &[(0, 1)]);
    let (_w, taken) = take(&mut a, 0).unwrap();
    assert!(!settle_loss(&mut a, &taken, true));
    assert!(a.windows.is_empty());
}

#[test]
fn a_swap_returns_homes_window_into_the_source_slot_and_d_selects_it() {
    let mut a = session("A", &[(0, 1), (3, 2)]);
    let (w, taken) = take(&mut a, 1).unwrap();
    let mut b = session("B", &[(0, 7), (1, 8)]);
    lend_in(&mut b, w);
    // the arm swapped Vec positions 1 and 2: the lent @2 is at index 1 now
    b.windows.swap(1, 2);
    let back = unlend_id(&mut b, 2, Some(8), 0, NO_LAST_WINDOW).unwrap();
    assert_eq!(ids(&b), vec![(0, 7), (1, 2)]);
    put_back(&mut a, &taken, back, true);
    assert_eq!(ids(&a), vec![(0, 1), (3, 8)]);
    assert_eq!((a.active_idx, a.last_window_idx), (1, 0), "-d selects the source index");
}

#[test]
fn the_source_resolves_like_the_command_inside_one_session() {
    let mut a = session("A", &[(0, 1), (2, 2), (5, 3)]);
    a.active_idx = 1;
    assert_eq!(resolve_source(&a, Kind::MoveWindow, ":5").unwrap(), (2, 3, None));
    assert_eq!(resolve_source(&a, Kind::MoveWindow, ":").unwrap(), (1, 2, None));
    assert_eq!(resolve_source(&a, Kind::MoveWindow, "").unwrap(), (1, 2, None));
    assert_eq!(resolve_source(&a, Kind::SwapWindow, "@1").unwrap(), (0, 1, None));
    assert!(resolve_source(&a, Kind::MoveWindow, ":9").unwrap_err().contains("can't find window"));
    let empty = session("E", &[]);
    assert!(resolve_source(&empty, Kind::BreakPane, ":0").is_err());
}

#[test]
fn a_hook_or_binding_line_names_its_own_session_as_the_source() {
    assert_eq!(with_own_source("move-window -t B:3", "A", None).as_deref(), Some("move-window -s =A: -t B:3"));
    assert_eq!(with_own_source("swapw -d -t B:0", "A", None).as_deref(), Some("swapw -s =A: -d -t B:0"));
    assert_eq!(with_own_source("break-pane -t B:", "A", Some(4)).as_deref(), Some("break-pane -s =A: -t B:"));
    // join-pane: the marked pane first, as tmux's default source
    assert_eq!(with_own_source("join-pane -t B:0", "A", Some(4)).as_deref(), Some("join-pane -s %4 -t B:0"));
    assert_eq!(with_own_source("join-pane -t B:0", "A", None).as_deref(), Some("join-pane -s =A: -t B:0"));
    // an explicit -s is kept
    assert_eq!(with_own_source("move-window -s A:2 -t B:3", "A", None).as_deref(), Some("move-window -s A:2 -t B:3"));
    assert_eq!(with_own_source("swap-pane -dsA:0.1 -t B:0", "A", None).as_deref(), Some("swap-pane -dsA:0.1 -t B:0"));
    // a session name that needs quoting stays one word
    let line = with_own_source("move-window -t B:3", "my work", None).unwrap();
    assert_eq!(crate::commands::parse_command_line(&line)[2], "=my work:");
    // not a move: left to the old route
    assert_eq!(with_own_source("select-window -t B:3", "A", None), None);
    assert_eq!(with_own_source("link-window -s A:1 -t B:3", "A", None), None);
}

#[test]
fn the_cli_join_source_keeps_or_gains_its_session() {
    use crate::server::shared::cli_join_source;
    assert_eq!(cli_join_source("ns__A", "B:1.0"), "B:1.0");
    assert_eq!(cli_join_source("ns__A", "=B:1"), "=B:1");
    assert_eq!(cli_join_source("ns__A", "%7"), "%7");
    assert_eq!(cli_join_source("ns__A", "@3"), "@3");
    assert_eq!(cli_join_source("ns__A", ":1.0"), "ns__A:1.0");
    assert_eq!(cli_join_source("ns__A", "1.0"), "ns__A:1.0");
    assert_eq!(cli_join_source("ns__A", ""), "ns__A:");
}

#[test]
fn outside_a_shared_server_the_cli_join_is_left_alone() {
    // No live marker for this namespace: the CLI keeps its old cross session
    // path, byte for byte (the default mode never reaches the new branch).
    let ns = format!("r23crossnomarker{}", std::process::id());
    assert_eq!(crate::server::shared::cli_join_in_process(Some(&ns), "x__A", "x__B", "A:0"), None);
}

// r27-shC (test_issue868_join_target_keeps_pane in shared mode, once floats
// were served): a cross session join-pane into a floating pane answered
// "can't find pane: 2" instead of the default mode's float refusal.
#[test]
fn a_join_target_index_past_the_tiled_panes_is_a_float() {
    // two tiled panes and one float: indexes 0, 1 tiled, 2 the float
    assert!(!float_slot(1, 0, 2, 1));
    assert!(float_slot(2, 0, 2, 1));
    assert!(!float_slot(3, 0, 2, 1), "past every pane is a missing pane");
    // pane-base-index 1: 1, 2 tiled, 3 the float
    assert!(float_slot(3, 1, 2, 1));
    assert!(!float_slot(0, 1, 2, 1) && !float_slot(2, 1, 2, 1));
    // no float: never
    assert!(!float_slot(2, 0, 2, 0));
}

#[test]
fn a_window_without_floats_has_no_float_target() {
    let app = session("B", &[(0, 1)]);
    let t = TempTarget { pane: Some(4), pane_is_id: true, ..Default::default() };
    assert!(!join_target_is_float(&app, &t));
    let t = TempTarget { win: Some(0), pane: Some(2), ..Default::default() };
    assert!(!join_target_is_float(&app, &t));
    assert!(!join_target_is_float(&app, &TempTarget::default()), "no pane named");
}
