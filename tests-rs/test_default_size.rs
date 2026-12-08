// `default-size` and the window-size fixes that go with it.
//
// tmux 3.8 (7f2a35ad): new-session without a client takes the global
// default-size with -x/-y in place and stores -x/-y as the session's
// default-size (cmd-new-session.c:249-280); a new window that no client sizes,
// or any new window under window-size manual, takes the session's
// default-size (resize.c:284-340); every window keeps its own manual size from
// window_create or resize-window (window.c:433-434, cmd-resize-window.c:109-112);
// window-size is a choice option and default-size has the pattern
// `[0-9]*x[0-9]*` (options-table.c:90-92, 805-811). psmux keeps 120x30 as
// the default of default-size, the size it has long given a session without a
// client.

use super::*;
use crate::types::{ControlClient, LayoutKind, Node, Window};

fn empty_window(id: usize, width: u16, height: u16) -> Window {
    Window {
        root: Node::Split {
            kind: LayoutKind::Horizontal,
            sizes: Vec::new(),
            children: Vec::new(),
        },
        active_path: Vec::new(),
        name: format!("w{}", id),
        id,
        area: Rect::new(0, 0, width, height),
        window_size: None,
        window_options: Default::default(),
        activity_flag: false,
        bell_flag: false,
        silence_flag: false,
        last_output_time: std::time::Instant::now(),
        last_seen_version: 0,
        manual_rename: false,
        layout_index: 0,
        pane_mru: Vec::new(),
        zoom_saved: None,
        linked_from: None,
        floating: Vec::new(),
        floating_focus: None,
    }
}

/// One window made at `width`x`height`, recorded the way the window
/// creation paths record it.
fn app_with_window(width: u16, height: u16) -> AppState {
    let mut app = AppState::new("test".to_string());
    app.windows.push(empty_window(3, width, height));
    app.window_indices = vec![0];
    app.client_area = Rect::new(0, 0, width, height);
    app.last_window_area = app.client_area;
    note_window_created(&mut app, 3);
    app
}

fn attach_client(app: &mut AppState, id: u64, size: (u16, u16)) {
    app.client_sizes.insert(id, size);
    app.latest_client_id = Some(id);
    app.latest_size_client_id = Some(id);
    refresh_dynamic_window_sizes(app);
}

fn control_client(client_id: u64, size: Option<(u16, u16)>) -> ControlClient {
    let (notification_tx, _notification_rx) = std::sync::mpsc::channel();
    ControlClient {
        client_id,
        cmd_counter: 0,
        echo_enabled: false,
        notification_tx,
        paused_panes: std::collections::HashSet::new(),
        subscriptions: std::collections::HashMap::new(),
        subscription_values: std::collections::HashMap::new(),
        subscription_last_check: std::collections::HashMap::new(),
        output_gate: Default::default(),
        size,
        window_sizes: Default::default(),
    }
}

// ── the default-size value ──

#[test]
fn pattern_is_tmux_fnmatch_of_digit_star_x_digit_star() {
    for good in ["100x40", "1x1", "80x24 ", "1abcx2zz", "12x3x4"] {
        assert!(default_size_pattern_matches(good), "{good:?} should match");
    }
    for bad in ["abc", "x40", "100x", "100", "", " 100x40", "100X40", "-1x5"] {
        assert!(!default_size_pattern_matches(bad), "{bad:?} should not match");
    }
}

#[test]
fn value_is_read_like_sscanf_percent_u_x_percent_u() {
    assert_eq!(parse_default_size("100x40"), Some((100, 40)));
    assert_eq!(parse_default_size("100x40junk"), Some((100, 40)));
    // fnmatch lets this through, but sscanf stops at the `a`.
    assert_eq!(parse_default_size("1abcx2"), None);
    // Kept within the window limits (resize.c:329-337).
    assert_eq!(parse_default_size("0x0"), Some((WINDOW_MINIMUM, WINDOW_MINIMUM)));
    assert_eq!(parse_default_size("99999x5"), Some((WINDOW_MAXIMUM, 5)));
}

#[test]
fn catalog_checks_both_options_and_keeps_120x30_as_the_default() {
    use crate::server::option_catalog::{default_for, validate_option_value};
    assert_eq!(default_for("default-size"), Some("120x30"));
    assert_eq!(validate_option_value("default-size", "100x40"), Ok(()));
    assert_eq!(
        validate_option_value("default-size", "abc"),
        Err("value is invalid: abc".to_string())
    );
    for value in ["largest", "smallest", "manual", "latest"] {
        assert_eq!(validate_option_value("window-size", value), Ok(()));
    }
    // options_find_choice compares with strcmp (options.c:1238-1254).
    assert_eq!(
        validate_option_value("window-size", "bogus"),
        Err("unknown value: bogus".to_string())
    );
    assert!(validate_option_value("window-size", "Latest").is_err());
}

#[test]
fn new_session_takes_the_global_value_with_x_or_y_in_place() {
    assert_eq!(new_session_size("100x40", None, None), (100, 40));
    assert_eq!(new_session_size("100x40", Some(90), None), (90, 40));
    assert_eq!(new_session_size("100x40", None, Some(20)), (100, 20));
    assert_eq!(new_session_size("100x40", Some(200), Some(50)), (200, 50));
    // A value without the WxH form falls back to psmux's default.
    assert_eq!(new_session_size("1abcx2", None, None), (120, 30));
}

// ── a new session ──

#[test]
fn a_session_without_x_y_takes_the_global_default_size() {
    let mut app = app_with_window(120, 30);
    app.default_size = "100x40".to_string();
    assert_eq!(size_new_session(&mut app, None, None), (100, 40));
    assert_eq!(app.windows[0].area, Rect::new(0, 0, 100, 40));
    assert_eq!(app.client_area, Rect::new(0, 0, 100, 40));
    // Without -x/-y the session holds no value of its own.
    assert!(!crate::server::options::session_overrides(&app, "default-size"));
}

#[test]
fn x_and_y_become_the_sessions_own_default_size() {
    let mut app = app_with_window(120, 30);
    app.default_size = "100x40".to_string();
    app.user_set_options.insert("default-size".to_string());
    assert_eq!(size_new_session(&mut app, Some(90), None), (90, 40));
    assert_eq!(app.windows[0].area, Rect::new(0, 0, 90, 40));
    assert_eq!(app.default_size, "90x40");
    assert!(crate::server::options::session_overrides(&app, "default-size"));
    assert_eq!(
        crate::server::options::global_session_option_value(&app, "default-size"),
        "100x40"
    );
    // Window 0 takes it as its manual size, as window_create would.
    assert_eq!(app.manual_window_sizes.get(&3), Some(&(90, 40)));
}

// ── a new window ──

#[test]
fn a_new_window_no_client_sizes_takes_default_size() {
    let mut app = app_with_window(120, 30);
    app.default_size = "100x40".to_string();
    assert_eq!(new_window_area(&app), Rect::new(0, 0, 100, 40));
}

#[test]
fn a_new_window_follows_the_clients_unless_window_size_is_manual() {
    let mut app = app_with_window(120, 30);
    app.default_size = "100x40".to_string();
    attach_client(&mut app, 1, (60, 20));
    assert_eq!(new_window_area(&app), Rect::new(0, 0, 60, 20));
    app.window_size = "manual".to_string();
    assert_eq!(new_window_area(&app), Rect::new(0, 0, 100, 40));
}

#[test]
fn a_control_client_that_told_its_size_counts_as_a_client() {
    let mut app = app_with_window(120, 30);
    app.default_size = "100x40".to_string();
    app.control_clients.insert(5, control_client(5, None));
    assert_eq!(new_window_area(&app), Rect::new(0, 0, 100, 40));
    app.control_clients.insert(6, control_client(6, Some((70, 20))));
    app.client_area = Rect::new(0, 0, 70, 20);
    assert_eq!(new_window_area(&app), Rect::new(0, 0, 70, 20));
}

// ── window-size manual returns a window to its own manual size ──

#[test]
fn switching_to_manual_returns_to_the_size_the_window_was_made_at() {
    let mut app = app_with_window(80, 24);
    attach_client(&mut app, 1, (60, 20));
    assert_eq!(app.windows[0].area, Rect::new(0, 0, 60, 20));

    app.window_size = "manual".to_string();
    refresh_dynamic_window_sizes(&mut app);
    assert_eq!(app.windows[0].area, Rect::new(0, 0, 80, 24));

    app.window_size = "latest".to_string();
    refresh_dynamic_window_sizes(&mut app);
    assert_eq!(app.windows[0].area, Rect::new(0, 0, 60, 20));
}

#[test]
fn resize_window_sets_the_manual_size_manual_returns_to() {
    let mut app = app_with_window(80, 24);
    attach_client(&mut app, 1, (60, 20));
    let request = parse_resize_window(&["-x", "70", "-y", "22"], Some("@3")).unwrap();
    apply_resize_window(&mut app, &request).unwrap();
    app.windows[0].window_size = Some("latest".to_string());
    refresh_dynamic_window_sizes(&mut app);
    assert_eq!(app.windows[0].area, Rect::new(0, 0, 60, 20));

    set_active_window_size_mode(&mut app, Some("manual".to_string())).unwrap();
    assert_eq!(app.windows[0].area, Rect::new(0, 0, 70, 22));
}

// ── a change to one window's window-size resizes it at once ──

#[test]
fn set_w_window_size_resizes_the_window_now() {
    let mut app = app_with_window(80, 24);
    attach_client(&mut app, 1, (60, 20));
    let request = parse_resize_window(&["-x", "70", "-y", "22"], Some("@3")).unwrap();
    apply_resize_window(&mut app, &request).unwrap();
    assert_eq!(app.windows[0].area, Rect::new(0, 0, 70, 22));

    let reply = crate::server::options::apply_set_window_option(
        &mut app, "@3", "window-size", "latest", false, false, false, false);
    assert_eq!(reply, "");
    assert_eq!(app.windows[0].area, Rect::new(0, 0, 60, 20));
}

#[test]
fn set_w_u_window_size_resizes_the_window_now() {
    let mut app = app_with_window(80, 24);
    attach_client(&mut app, 1, (60, 20));
    let request = parse_resize_window(&["-x", "70", "-y", "22"], Some("@3")).unwrap();
    apply_resize_window(&mut app, &request).unwrap();

    let reply = crate::server::options::apply_set_window_option(
        &mut app, "@3", "window-size", "", true, false, false, false);
    assert_eq!(reply, "");
    assert_eq!(app.windows[0].window_size, None);
    assert_eq!(app.windows[0].area, Rect::new(0, 0, 60, 20));
}

#[test]
fn set_w_window_size_refuses_an_unknown_value() {
    let mut app = app_with_window(80, 24);
    let reply = crate::server::options::apply_set_window_option(
        &mut app, "@3", "window-size", "bogus", false, false, false, false);
    assert_eq!(reply, "ERROR: unknown value: bogus");
    assert_eq!(app.windows[0].window_size, None);
    assert_eq!(
        set_active_window_size_mode(&mut app, Some("bogus".to_string())),
        Err("unknown value: bogus".to_string())
    );
}

// ── the claim of a standby ──

#[test]
fn claim_session_carries_d_for_a_detached_new_session() {
    let args = ["s", "C:\\work", "-p", "normal", "-x", "90", "-d", "-E", "00"];
    let parsed = crate::util::parse_claim_args_full(&args);
    assert!(parsed.detached);
    assert_eq!(parsed.width, Some(90));
    assert_eq!(parsed.height, None);
    assert_eq!(parsed.positionals, vec!["s".to_string(), "C:\\work".to_string()]);
    assert_eq!(parsed.env_inline.as_deref(), Some("00"));
    let attached = crate::util::parse_claim_args_full(&["s", "-p", "normal"]);
    assert!(!attached.detached);
}
