// #1175: tmux's window and pane drawing options taken with `set-option -p`.
// Claude Code's teammate backend sets window-style, pane-border-style,
// pane-active-border-style and pane-border-format on each teammate pane;
// psmux refused them all. Expectations are tmux 3.4 (WSL) and tmux master
// options-table.c, where these have OPTIONS_TABLE_WINDOW|OPTIONS_TABLE_PANE.

use super::*;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::types::{LayoutKind, Node};
use ratatui::layout::Rect;

#[derive(Default)]
struct NullWriter;

impl crate::pane::PaneInputSink for NullWriter {}

impl std::io::Write for NullWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> { Ok(buf.len()) }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

fn make_pane(id: usize) -> Pane {
    let (master, _sink) = crate::util::stub_pane_pty(portable_pty::PtySize { rows: 10, cols: 40, pixel_width: 0, pixel_height: 0 });
    let epoch = Instant::now() - Duration::from_secs(2);
    Pane {
        master,
        writer: Box::new(NullWriter),
        child: crate::util::StubChild::exited(),
        term: Arc::new(Mutex::new(vt100::Parser::new(10, 40, 100))),
        last_rows: 10,
        last_cols: 40,
        id,
        title: format!("t{}", id),
        title_locked: true,
        child_pid: None,
        data_version: Arc::new(AtomicU64::new(0)),
        last_title_check: epoch,
        last_infer_title: epoch,
        dead: false,
        dead_info: None,
        last_text_input: None,
        last_special_key: None,
        vt_bridge_cache: None,
        vti_mode_cache: None,
        mouse_input_cache: None,
        win32_input_latched: false,
        input_off: false,
        scroll_fg_cache: None,
        mouse_proto_owner: None,
        wheel_auth: None,
        cursor_shape: Arc::new(AtomicU8::new(0)),
        bell_pending: Arc::new(AtomicBool::new(false)),
        cpr_pending: Arc::new(AtomicBool::new(false)),
        color_query_pending: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        copy_state: None,
        live_term: None,
        pane_style: None,
        pane_options: Default::default(),
        squelch_until: None,
        output_ring: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        spawned_at: None,
        start_command: String::new(),
        cwd_hint: None,
    }
}

fn make_window(id: usize, panes: Vec<Pane>, active: usize) -> Window {
    let n = panes.len();
    Window {
        root: Node::Split {
            kind: LayoutKind::Horizontal,
            sizes: vec![100 / n as u16; n],
            children: panes.into_iter().map(Node::Leaf).collect(),
        },
        active_path: vec![active],
        name: "w".to_string(),
        id,
        area: Rect::new(0, 0, 80, 10),
        window_size: None,
        window_options: Default::default(),
        activity_flag: false,
        bell_flag: false,
        silence_flag: false,
        last_output_time: Instant::now(),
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

/// One window (@5) holding %1 and %2, %2 active.
fn app() -> AppState {
    let mut app = AppState::new("t1175".to_string());
    app.window_base_index = 0;
    app.pane_base_index = 0;
    app.windows.push(make_window(5, vec![make_pane(1), make_pane(2)], 1));
    app.active_idx = 0;
    app
}

fn set(app: &mut AppState, target: &str, name: &str, value: &str) -> String {
    crate::server::options::apply_set_pane_option(app, target, name, value, false, false, false, false)
}

fn own(app: &AppState, id: usize, name: &str) -> Option<String> {
    let mut found = None;
    each_pane(&app.windows[0].root, &mut |p| {
        if p.id == id {
            found = p.pane_options.get(name).cloned();
        }
    });
    found
}

#[test]
fn the_claude_code_teammate_writes_are_taken_and_stored_on_that_pane() {
    let mut app = app();
    for (name, value) in [
        ("window-style", "bg=default,fg=blue"),
        ("pane-border-style", "fg=blue"),
        ("pane-active-border-style", "fg=blue"),
        ("pane-border-format", "#[fg=blue,bold] #{pane_title} #[default]"),
    ] {
        assert_eq!(set(&mut app, "%2", name, value), "", "{}", name);
        assert_eq!(own(&app, 2, name).as_deref(), Some(value));
        assert_eq!(own(&app, 1, name), None, "{} must stay on %2", name);
    }
    assert!(app.pane_style_local);
}

#[test]
fn every_tmux_window_and_pane_drawing_option_is_taken() {
    let mut app = app();
    for (name, value) in [
        ("window-style", "bg=colour52"),
        ("window-active-style", "bg=colour53"),
        ("pane-border-style", "fg=colour201"),
        ("pane-active-border-style", "fg=colour202"),
        ("pane-border-format", "x"),
        ("pane-border-lines", "double"),
        ("pane-border-status", "bottom"),
    ] {
        assert_eq!(set(&mut app, "%1", name, value), "", "{}", name);
        assert!(crate::server::options::PANE_OPTION_NAMES.contains(&name), "{} listed for show -pA", name);
    }
}

#[test]
fn unset_append_only_if_unset_and_bad_choices_behave_as_tmux() {
    let mut app = app();
    // tmux 3.4: bg=red, then -a ,fg=blue -> bg=red,,fg=blue.
    set(&mut app, "%1", "window-style", "bg=red");
    let r = crate::server::options::apply_set_pane_option(&mut app, "%1", "window-style", ",fg=blue", false, true, false, false);
    assert_eq!(r, "");
    assert_eq!(own(&app, 1, "window-style").as_deref(), Some("bg=red,,fg=blue"));
    // A format appends without a comma.
    set(&mut app, "%1", "pane-border-format", "a");
    crate::server::options::apply_set_pane_option(&mut app, "%1", "pane-border-format", "b", false, true, false, false);
    assert_eq!(own(&app, 1, "pane-border-format").as_deref(), Some("ab"));
    // -a with no own value sets it.
    crate::server::options::apply_set_pane_option(&mut app, "%2", "pane-border-style", "fg=red", false, true, false, false);
    assert_eq!(own(&app, 2, "pane-border-style").as_deref(), Some("fg=red"));
    // -o: already set, silent with -q.
    let r = crate::server::options::apply_set_pane_option(&mut app, "%1", "window-style", "bg=green", false, false, true, false);
    assert_eq!(r, "ERROR: already set: window-style");
    let r = crate::server::options::apply_set_pane_option(&mut app, "%1", "window-style", "bg=green", false, false, true, true);
    assert_eq!(r, "");
    assert_eq!(own(&app, 1, "window-style").as_deref(), Some("bg=red,,fg=blue"));
    // -u removes; removing an absent one is no error.
    let r = crate::server::options::apply_set_pane_option(&mut app, "%1", "window-style", "", true, false, false, false);
    assert_eq!(r, "");
    assert_eq!(own(&app, 1, "window-style"), None);
    let r = crate::server::options::apply_set_pane_option(&mut app, "%1", "window-style", "", true, false, false, false);
    assert_eq!(r, "");
    // tmux: "unknown value: bogus".
    assert_eq!(set(&mut app, "%1", "pane-border-lines", "bogus"), "ERROR: unknown value: bogus");
    assert_eq!(set(&mut app, "%1", "pane-border-status", "sideways"), "ERROR: unknown value: sideways");
    assert_eq!(own(&app, 1, "pane-border-lines"), None);
    // An unknown pane is an error, not a write elsewhere.
    assert_eq!(set(&mut app, "%9", "window-style", "bg=red"), "ERROR: can't find pane: %9");
}

#[test]
fn a_frame_carries_nothing_until_a_pane_or_window_has_a_style() {
    let mut app = app();
    let mut buf = String::from("{\"layout\":1}");
    append_frame_json(&app, &mut buf);
    assert_eq!(buf, "{\"layout\":1}");
    // Lines and status do not change a tiled pane's drawing, so they add nothing.
    set(&mut app, "%1", "pane-border-lines", "double");
    append_frame_json(&app, &mut buf);
    assert_eq!(buf, "{\"layout\":1}");
    assert!(!app.pane_style_local);
}

#[test]
fn a_frame_carries_each_panes_own_styles_over_its_windows() {
    let mut app = app();
    set(&mut app, "%1", "window-style", "bg=colour52");
    set(&mut app, "%2", "pane-active-border-style", "fg=colour202");
    crate::server::options::set_window_option(&mut app, 0, "pane-border-style", "fg=colour33").unwrap();
    let mut buf = String::from("{\"layout\":1}");
    append_frame_json(&app, &mut buf);
    assert_eq!(
        buf,
        "{\"layout\":1,\"pane_looks\":[\
{\"id\":1,\"s\":\"bg=colour52\",\"b\":\"fg=colour33\"},\
{\"id\":2,\"b\":\"fg=colour33\",\"ab\":\"fg=colour202\"}]}"
    );
    // The pane's own value wins over the window's.
    set(&mut app, "%1", "pane-border-style", "fg=colour201");
    let mut buf = String::from("{}");
    append_frame_json(&app, &mut buf);
    assert!(buf.contains("{\"id\":1,\"s\":\"bg=colour52\",\"b\":\"fg=colour201\"}"), "{}", buf);
}

#[test]
fn a_style_is_expanded_for_its_own_pane() {
    let mut app = app();
    set(&mut app, "%1", "window-style", "bg=#{?#{==:#{pane_id},%1},red,blue}");
    let mut buf = String::from("{}");
    append_frame_json(&app, &mut buf);
    assert!(buf.contains("\"s\":\"bg=red\""), "{}", buf);
}

#[test]
fn the_border_format_is_the_panes_then_the_windows_then_the_global() {
    let mut app = app();
    let window = &app.windows[0];
    let mut seen = Vec::new();
    each_pane(&window.root, &mut |p| seen.push(border_format(window, p, "G").to_string()));
    assert_eq!(seen, ["G", "G"]);
    crate::server::options::set_window_option(&mut app, 0, "pane-border-format", "W").unwrap();
    set(&mut app, "%2", "pane-border-format", "P");
    let window = &app.windows[0];
    let mut seen = Vec::new();
    each_pane(&window.root, &mut |p| seen.push(border_format(window, p, "G").to_string()));
    assert_eq!(seen, ["W", "P"]);
}

#[test]
fn select_pane_dash_p_sets_both_content_styles_as_tmux() {
    let mut pane = make_pane(7);
    select_pane_style(&mut pane, "bg=red");
    assert_eq!(pane.pane_options.get("window-style").map(String::as_str), Some("bg=red"));
    assert_eq!(pane.pane_options.get("window-active-style").map(String::as_str), Some("bg=red"));
}

#[test]
fn a_panes_own_window_style_answers_its_default_background() {
    // tmux answers OSC 11 ; ? from the pane's own window-style (tty.c
    // tty_default_colours over wp->options); the other pane keeps none.
    let mut app = app();
    set(&mut app, "%1", "window-style", "bg=green");
    crate::style_colours::reconcile(&mut app);
    fn bg(app: &AppState, id: usize) -> Option<(u8, u8, u8)> {
        let mut out = None;
        each_pane(&app.windows[0].root, &mut |p| {
            if p.id == id {
                out = Some(p.term.lock().unwrap().screen().default_background());
            }
        });
        out.unwrap()
    }
    assert_eq!(bg(&app, 1), Some((0, 0x80, 0)));
    assert_eq!(bg(&app, 2), None);
    // Unset: the pane goes back to the global (none).
    crate::server::options::apply_set_pane_option(&mut app, "%1", "window-style", "", true, false, false, false);
    crate::style_colours::reconcile(&mut app);
    assert_eq!(bg(&app, 1), None);
}

// ── `set -w`: the window level of the same options (#1175 follow up) ──

fn setw(app: &mut AppState, name: &str, value: &str, append: bool) -> String {
    crate::server::options::apply_set_window_option(app, "@5", name, value, false, append, false, false)
}

fn two_windows() -> AppState {
    let mut app = app();
    app.windows.push(make_window(6, vec![make_pane(3)], 0));
    app
}

#[test]
fn set_w_stores_every_drawing_option_on_that_window_only() {
    let mut app = two_windows();
    for (name, value) in [
        ("window-style", "bg=colour52"),
        ("window-active-style", "bg=colour55"),
        ("pane-border-style", "fg=colour201"),
        ("pane-active-border-style", "fg=colour202"),
        ("pane-border-format", "W"),
        ("pane-border-lines", "double"),
        ("pane-border-status", "top"),
    ] {
        let global = app.builtin_text_options.get(name).cloned();
        assert_eq!(setw(&mut app, name, value, false), "", "{}", name);
        assert_eq!(app.windows[0].window_options.get(name).map(String::as_str), Some(value), "{}", name);
        assert_eq!(app.windows[1].window_options.get(name), None, "{} must stay on @5", name);
        assert_eq!(app.builtin_text_options.get(name).cloned(), global, "{}: global untouched", name);
        assert_eq!(window_value(&app, app.windows.get(0), name), Some(value));
        assert!(crate::server::options::is_window_option(name), "{} is a window option", name);
    }
}

#[test]
fn set_w_appends_a_style_with_a_comma_and_refuses_bad_choices() {
    // tmux 3.4: set -w fg=red, then -wa ,bg=blue -> fg=red,,bg=blue.
    let mut app = two_windows();
    setw(&mut app, "pane-border-style", "fg=red", false);
    assert_eq!(setw(&mut app, "pane-border-style", ",bg=blue", true), "");
    assert_eq!(app.windows[0].window_options.get("pane-border-style").map(String::as_str), Some("fg=red,,bg=blue"));
    setw(&mut app, "pane-border-lines", "double", false);
    assert_eq!(setw(&mut app, "pane-border-lines", "bogus", false), "ERROR: unknown value: bogus");
    assert_eq!(setw(&mut app, "pane-border-status", "sideways", false), "ERROR: unknown value: sideways");
    assert_eq!(app.windows[0].window_options.get("pane-border-lines").map(String::as_str), Some("double"));
    // -wu: the window inherits again.
    crate::server::options::apply_set_window_option(&mut app, "@5", "pane-border-lines", "", true, false, false, false);
    assert_eq!(app.windows[0].window_options.get("pane-border-lines"), None);
}

#[test]
fn the_frame_carries_the_shown_windows_border_status_and_lines() {
    let mut app = two_windows();
    app.builtin_text_options.insert("pane-border-status".into(), "bottom".into());
    let frame = |app: &AppState| {
        let mut buf = String::from("{\"a\":1}");
        append_border_frame_json(app, &mut buf);
        buf
    };
    assert_eq!(frame(&app), "{\"a\":1,\"pane_border_status\":\"bottom\"}");
    setw(&mut app, "pane-border-status", "top", false);
    setw(&mut app, "pane-border-format", "W", false);
    setw(&mut app, "pane-border-lines", "heavy", false);
    assert_eq!(frame(&app), "{\"a\":1,\"pane_border_status\":\"top\",\"pane_border_format\":\"W\",\"pane_border_lines\":\"heavy\"}");
    // The other window shows the global values.
    app.active_idx = 1;
    assert_eq!(frame(&app), "{\"a\":1,\"pane_border_status\":\"bottom\"}");
}

#[test]
fn a_panes_value_beats_its_windows_which_beats_the_global() {
    let mut app = two_windows();
    setw(&mut app, "window-style", "bg=colour52", false);
    set(&mut app, "%1", "window-style", "bg=colour53");
    let mut buf = String::from("{}");
    append_frame_json(&app, &mut buf);
    assert!(buf.contains("{\"id\":1,\"s\":\"bg=colour53\"}"), "{}", buf);
    assert!(buf.contains("{\"id\":2,\"s\":\"bg=colour52\"}"), "{}", buf);
    // The other window holds nothing of its own: its pane is not in the frame.
    app.active_idx = 1;
    let mut buf = String::from("{}");
    append_frame_json(&app, &mut buf);
    assert_eq!(buf, "{}");
}
