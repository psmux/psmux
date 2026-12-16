// #1164 (owner ruling: behave exactly as tmux). tmux reads `base-index` only
// when it gives a window an index (spawn.c and session_attach pass
// `-1 - base-index`, winlink_next_index in window.c picks the first free
// index from there) and when it renumbers (session_renumber_windows, for
// renumber-windows and move-window -r). A `set base-index N` leaves every
// existing window's number alone. Checked on tmux 3.4:
//
//   windows 0 1 2, set -g base-index 1   -> 0 1 2
//   new-window                           -> 0 1 2 3
//   kill 1, new-window                   -> 0 1 2 3 (the gap is filled)
//   set -g base-index 5, new-window      -> 1 2 3 5
//   move-window -r                       -> 5 6 7 8
//
// psmux used to shift every window by the difference
// (rebase_window_indices) and to append new windows past the highest index.
// The shift survives only while the startup config still runs
// (`startup_numbering`): tmux makes the first window after the whole config,
// psmux before it, so there the windows made so far follow the base.

use super::*;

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

fn app_with_windows(indices: &[usize]) -> AppState {
    let mut app = AppState::new("test_session".to_string());
    for (i, _) in indices.iter().enumerate() {
        app.windows.push(make_window(&format!("w{i}"), i));
    }
    app.window_indices = indices.to_vec();
    app
}

#[test]
fn set_base_index_keeps_existing_window_numbers() {
    let mut app = app_with_windows(&[0, 1, 2]);
    app.set_window_base_index(1);
    assert_eq!(app.window_indices, vec![0, 1, 2], "tmux renumbers nothing on set base-index");
    assert_eq!(app.window_base_index, 1);
    app.set_window_base_index(0);
    assert_eq!(app.window_indices, vec![0, 1, 2]);
}

#[test]
fn set_base_index_keeps_gaps_and_high_numbers() {
    let mut app = app_with_windows(&[3, 4, 5]);
    app.window_base_index = 3;
    app.set_window_base_index(0);
    assert_eq!(app.window_indices, vec![3, 4, 5]);
}

#[test]
fn next_index_is_first_free_from_current_base() {
    // tmux: windows 0 1 2 with base-index 1, new-window takes 3.
    let mut app = app_with_windows(&[0, 1, 2]);
    app.set_window_base_index(1);
    assert_eq!(app.next_window_index(), 3);
    // A gap at or above the base is filled first.
    let mut app = app_with_windows(&[0, 2, 3]);
    app.set_window_base_index(1);
    assert_eq!(app.next_window_index(), 1);
    // A gap below the base is not.
    let mut app = app_with_windows(&[1, 2]);
    app.set_window_base_index(5);
    assert_eq!(app.next_window_index(), 5);
    let mut app = app_with_windows(&[3, 4, 5]);
    app.window_base_index = 3;
    app.set_window_base_index(0);
    assert_eq!(app.next_window_index(), 0, "base-index 0 under windows 3 4 5 gives 0");
}

#[test]
fn next_index_wraps_to_zero_past_int_max() {
    // winlink_next_index wraps from INT_MAX to 0.
    let max = i32::MAX as usize;
    let mut app = app_with_windows(&[0, max]);
    app.set_window_base_index(max);
    assert_eq!(app.next_window_index(), 1);
}

#[test]
fn renumber_uses_the_base_in_effect_now() {
    let mut app = app_with_windows(&[1, 2, 3, 5]);
    app.window_base_index = 1;
    app.set_window_base_index(5);
    app.renumber_windows();
    assert_eq!(app.window_indices, vec![5, 6, 7, 8]);
}

#[test]
fn move_window_without_index_takes_next_free_from_base() {
    let mut app = app_with_windows(&[0, 1, 2]);
    app.set_window_base_index(1);
    // move-window -s :0 with no -t: tmux puts it at the first free index
    // from base-index (3), not one past the highest.
    app.move_window(Some(":0"), None, true, false, false, false).unwrap();
    assert_eq!(app.window_indices, vec![1, 2, 3]);
}

#[test]
fn startup_config_moves_windows_made_before_it() {
    // While the startup config runs, the window psmux already made stands in
    // for the one tmux makes after the config: it follows the base.
    let mut app = app_with_windows(&[0]);
    app.startup_numbering = true;
    app.set_window_base_index(1);
    assert_eq!(app.window_indices, vec![1]);
    app.set_window_base_index(1);
    assert_eq!(app.window_indices, vec![1], "the job replaying the line changes nothing");
    app.startup_numbering = false;
    app.set_window_base_index(0);
    assert_eq!(app.window_indices, vec![1], "after the config, a change renumbers nothing");
}

#[test]
fn startup_shift_clamps_at_zero() {
    let mut app = app_with_windows(&[0]);
    app.window_base_index = 5;
    app.startup_numbering = true;
    app.set_window_base_index(0);
    assert_eq!(app.window_indices, vec![0]);
}

#[test]
fn set_base_index_without_windows_does_not_fabricate_entries() {
    let mut app = AppState::new("test_session".to_string());
    app.startup_numbering = true;
    app.set_window_base_index(1);
    assert!(app.window_indices.is_empty());
    assert_eq!(app.next_window_index(), 1);
}

#[test]
fn base_index_bounds_match_tmux() {
    use crate::server::option_catalog::validate_option_value;
    assert!(validate_option_value("base-index", "2147483647").is_ok());
    assert_eq!(validate_option_value("base-index", "2147483648").unwrap_err(), "value is too large: 2147483648");
    assert_eq!(validate_option_value("base-index", "-1").unwrap_err(), "value is too small: -1");
    assert!(validate_option_value("pane-base-index", "65535").is_ok());
    assert_eq!(validate_option_value("pane-base-index", "65536").unwrap_err(), "value is too large: 65536");
}
