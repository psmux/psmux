// `#{monitor-silence}` and the other window options read the window's own
// value first, as tmux's format_find reads an option name through the pane's
// chain (pane, window, global window). psmux read the global value, so after
// `set -w monitor-silence 5` the format still printed 0 while tmux prints 5.

use crate::types::AppState;

fn make_window(name: &str, id: usize) -> crate::types::Window {
    crate::types::Window {
        root: crate::types::Node::Split {
            kind: crate::types::LayoutKind::Horizontal,
            sizes: vec![],
            children: vec![],
        },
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

fn app2() -> AppState {
    let mut app = AppState::new("wofmt".to_string());
    app.windows.push(make_window("zero", 0));
    app.windows.push(make_window("one", 1));
    app
}

#[test]
fn window_option_format_reads_the_window_value() {
    let mut app = app2();
    app.windows[1].window_options.insert("monitor-silence".into(), "5".into());
    assert_eq!(super::expand_format_for_window("#{monitor-silence}", &app, 1), "5");
    assert_eq!(super::expand_format_for_window("#{monitor-silence}", &app, 0), "0", "window 0 has no value of its own");
}

#[test]
fn automatic_rename_follows_a_manual_rename() {
    let mut app = app2();
    app.windows[0].manual_rename = true;
    assert_eq!(super::expand_format_for_window("#{automatic-rename}", &app, 0), "off");
    assert_eq!(super::expand_format_for_window("#{automatic-rename}", &app, 1), "on");
}

#[test]
fn conditional_on_a_window_option_reads_the_window() {
    let mut app = app2();
    app.windows[0].window_options.insert("monitor-silence".into(), "9".into());
    assert_eq!(super::expand_format_for_window("#{?#{==:#{monitor-silence},9},yes,no}", &app, 0), "yes");
    assert_eq!(super::expand_format_for_window("#{?#{==:#{monitor-silence},9},yes,no}", &app, 1), "no");
}

#[test]
fn session_options_are_unchanged() {
    let app = app2();
    assert_eq!(super::expand_format_for_window("#{status}", &app, 0), crate::server::options::get_option_value(&app, "status"));
}
