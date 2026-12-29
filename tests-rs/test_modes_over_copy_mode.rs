// Customize mode, a clock, a menu, a popup, a confirm prompt or display-panes
// opened over copy mode hands the pane back to copy mode when it closes.
//
// tmux stacks a pane's modes (`window_pane_set_mode`, window.c:1744 at tag
// 3.8a): customize-mode or clock-mode opened in copy mode goes on top, and
// closing it gives the pane back to copy mode (`window_pane_reset_mode`,
// window.c:1798). A menu, popup or confirm prompt is drawn by the client and
// leaves the pane's mode alone. psmux keeps one mode in `AppState::mode`, so
// opening any of them replaced copy mode: closing it left the pane in no mode
// while the copy state parked on it still drew the copy mode indicator.
// Registered from src/window_ops.rs (window_ops_tests).

use super::make_window_with_two_panes;
use crate::commands::execute_command_string;
use crate::copy_mode::{close_overlay, open_clock, switch_with_copy_save, sync_copy_snapshot};
use crate::input::{send_key_to_active, send_text_to_active};
use crate::types::{AppState, Mode, Node, Pane};
use ratatui::layout::Rect;

const LEFT: usize = 1;
const RIGHT: usize = 2;

fn app_with_two_panes() -> AppState {
    let mut app = AppState::new("modes-over-copy".to_string());
    app.last_window_area = Rect::new(0, 0, 10, 5);
    app.windows.push(make_window_with_two_panes(LEFT, RIGHT));
    app.active_idx = 0;
    app
}

/// The left pane focused and in copy mode, its cursor moved off the start.
fn app_in_copy_mode() -> AppState {
    let mut app = app_with_two_panes();
    crate::copy_mode::enter_copy_mode(&mut app);
    app.copy_pos = Some((2, 3));
    app
}

fn in_mode(app: &AppState, pane_id: usize) -> String {
    crate::format::expand_format_for_pane_by_id("#{pane_in_mode}", app, pane_id)
}

/// The left (0) or right (1) pane of the window.
fn pane(app: &AppState, index: usize) -> &Pane {
    match &app.windows[0].root {
        Node::Split { children, .. } => match &children[index] {
            Node::Leaf(p) => p,
            _ => panic!("pane {index} is a split"),
        },
        _ => panic!("the window is not split"),
    }
}

fn left_parked(app: &AppState) -> bool {
    pane(app, 0).copy_state.is_some()
}

fn assert_back_in_copy_mode(app: &AppState) {
    assert!(matches!(app.mode, Mode::CopyMode), "copy mode is back, not {:?}", std::mem::discriminant(&app.mode));
    assert_eq!(app.copy_pos, Some((2, 3)), "with the cursor where it was");
    assert_eq!(in_mode(app, LEFT), "1");
}

#[test]
fn closing_customize_mode_goes_back_to_copy_mode() {
    let mut app = app_in_copy_mode();
    crate::customize::open(&mut app);
    assert!(matches!(app.mode, Mode::CustomizeMode { .. }));
    close_overlay(&mut app);
    assert_back_in_copy_mode(&app);
}

#[test]
fn a_key_that_closes_the_clock_goes_back_to_copy_mode() {
    let mut app = app_in_copy_mode();
    open_clock(&mut app);
    assert!(matches!(app.mode, Mode::ClockMode));
    assert!(app.clock_panes.is_empty(), "the clock is the live mode, not a parked one");
    send_key_to_active(&mut app, "q").unwrap();
    assert_back_in_copy_mode(&app);
}

#[test]
fn clock_mode_twice_is_one_clock() {
    let mut app = app_in_copy_mode();
    open_clock(&mut app);
    open_clock(&mut app);
    assert!(matches!(app.mode, Mode::ClockMode));
    assert!(app.clock_panes.is_empty(), "the second clock-mode keeps the clock the pane has");
    send_key_to_active(&mut app, "q").unwrap();
    assert_back_in_copy_mode(&app);
}

#[test]
fn a_menu_over_the_clock_goes_back_to_the_clock_then_copy_mode() {
    let mut app = app_in_copy_mode();
    open_clock(&mut app);
    execute_command_string(&mut app, "display-menu one 1 \"display x\"").unwrap();
    assert!(matches!(app.mode, Mode::MenuMode { .. }));
    send_key_to_active(&mut app, "escape").unwrap();
    assert!(matches!(app.mode, Mode::ClockMode), "the clock comes back first");
    send_key_to_active(&mut app, "q").unwrap();
    assert_back_in_copy_mode(&app);
}

#[test]
fn a_confirm_prompt_answered_no_goes_back_to_copy_mode() {
    let mut app = app_in_copy_mode();
    execute_command_string(&mut app, "confirm-before \"display x\"").unwrap();
    assert!(matches!(app.mode, Mode::ConfirmMode { .. }));
    send_text_to_active(&mut app, "n").unwrap();
    assert_back_in_copy_mode(&app);
}

#[test]
fn a_confirmed_command_runs_in_copy_mode() {
    // tmux runs it with the pane still in copy mode, so `copy-mode -q`
    // finds the mode to leave.
    let mut app = app_in_copy_mode();
    execute_command_string(&mut app, "confirm-before \"copy-mode -q\"").unwrap();
    send_text_to_active(&mut app, "y").unwrap();
    assert!(matches!(app.mode, Mode::Passthrough), "copy-mode -q left copy mode");
    assert!(!left_parked(&app), "and nothing of it is left on the pane");
    assert_eq!(in_mode(&app, LEFT), "0");
}

#[test]
fn display_panes_choosing_another_pane_leaves_copy_mode_on_the_first() {
    let mut app = app_in_copy_mode();
    execute_command_string(&mut app, "display-panes").unwrap();
    assert!(matches!(app.mode, Mode::PaneChooser { .. }));
    send_text_to_active(&mut app, "1").unwrap();
    assert_eq!(app.windows[0].active_path, vec![1], "the right pane has the focus");
    assert!(matches!(app.mode, Mode::Passthrough), "the right pane is in no mode");
    assert_eq!(in_mode(&app, RIGHT), "0");
    assert_eq!(in_mode(&app, LEFT), "1", "the left pane is still in copy mode");
    switch_with_copy_save(&mut app, |app| app.windows[0].active_path = vec![0]);
    assert_back_in_copy_mode(&app);
}

#[test]
fn copy_mode_keeps_its_screen_while_something_is_over_it() {
    let mut app = app_in_copy_mode();
    sync_copy_snapshot(&mut app);
    crate::customize::open(&mut app);
    sync_copy_snapshot(&mut app);
    assert!(pane(&app, 0).live_term.is_some(), "the pane still shows the copy mode screen it had");
    close_overlay(&mut app);
    assert_back_in_copy_mode(&app);
}

#[test]
fn closing_with_no_copy_mode_under_it_leaves_no_mode() {
    let mut app = app_with_two_panes();
    crate::customize::open(&mut app);
    close_overlay(&mut app);
    assert!(matches!(app.mode, Mode::Passthrough));
    assert_eq!(in_mode(&app, LEFT), "0");
    assert!(!left_parked(&app));
}

/// Each leaf's (id, clock, copy_mode) in tree order, from the fast dump the
/// server pushes to clients and from the serde one (`dump-layout`).
fn marks(app: &mut AppState) -> (Vec<(usize, bool, bool)>, Vec<(usize, bool, bool)>) {
    use crate::layout::LayoutJson;
    fn walk(layout: &LayoutJson) -> Vec<(usize, bool, bool)> {
        match layout {
            LayoutJson::Leaf { id, clock, copy_mode, .. } => vec![(*id, *clock, *copy_mode)],
            LayoutJson::Split { children, .. } => children.iter().flat_map(walk).collect(),
        }
    }
    let fast = crate::layout::dump_layout_json_fast(app).expect("fast dump");
    let fast: LayoutJson = serde_json::from_str(&fast).expect("fast dump parses");
    let slow = crate::layout::dump_layout_json(app).expect("serde dump");
    let slow: LayoutJson = serde_json::from_str(&slow).expect("serde dump parses");
    (walk(&fast), walk(&slow))
}

#[test]
fn the_clock_over_copy_mode_is_what_the_pane_shows() {
    // The client draws a clock only on a pane the frame does not mark as in
    // copy mode, so the clock over copy mode has to win the mark.
    let mut app = app_in_copy_mode();
    open_clock(&mut app);
    let (fast, slow) = marks(&mut app);
    assert_eq!(fast, vec![(LEFT, true, false), (RIGHT, false, false)]);
    assert_eq!(slow, fast, "the serde dump marks the same");

    // The focus leaves: the clock stays on top of the copy mode under it.
    switch_with_copy_save(&mut app, |app| app.windows[0].active_path = vec![1]);
    let (fast, slow) = marks(&mut app);
    assert_eq!(fast, vec![(LEFT, true, false), (RIGHT, false, false)]);
    assert_eq!(slow, fast);

    // Back on the left the clock is live again, and its key gives copy mode back.
    switch_with_copy_save(&mut app, |app| app.windows[0].active_path = vec![0]);
    assert!(matches!(app.mode, Mode::ClockMode));
    send_key_to_active(&mut app, "q").unwrap();
    assert_back_in_copy_mode(&app);
    let (fast, slow) = marks(&mut app);
    assert_eq!(fast, vec![(LEFT, false, true), (RIGHT, false, false)]);
    assert_eq!(slow, fast);
}
