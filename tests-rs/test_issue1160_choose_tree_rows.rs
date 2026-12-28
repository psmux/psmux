// Issue #1160: choose-tree rows carry tmux's default tree format, and
// `choose-tree -F` sets the row text.
//
// tmux window-tree.c expands the tree's format once per row with
// `format_single(NULL, data->format, NULL, s, wl, wp)`: the session row with
// the session alone, a window row with its window, a pane row with its pane,
// and WINDOW_TREE_DEFAULT_FORMAT branches on #{pane_format},
// #{window_format} and #{session_format} to draw each kind. A window row
// shows the pane title when the window has one pane and the title is set and
// is not #{host_short}.
//
// psmux drew a fixed `0: pwsh (1 panes)` on the client and never read -F.
// These tests drive the server's row expansion (`list_tree_rows_json`) over a
// pane tree with no psmux server, the wire line the client sends, the reply
// parser, the row label and the -F plumbing. Registered from src/util.rs.

use super::*;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::types::{LayoutKind, Node};

#[derive(Default)]
struct NullWriter;

impl crate::pane::PaneInputSink for NullWriter {}

impl std::io::Write for NullWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> { Ok(buf.len()) }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

fn make_pane(id: usize, title: &str) -> crate::types::Pane {
    let (master, _sink) = crate::util::stub_pane_pty(portable_pty::PtySize { rows: 10, cols: 40, pixel_width: 0, pixel_height: 0 });
    let epoch = Instant::now() - Duration::from_secs(2);
    crate::types::Pane {
        master,
        writer: Box::new(NullWriter),
        child: crate::util::StubChild::exited(),
        term: Arc::new(Mutex::new(vt100::Parser::new(10, 40, 100))),
        last_rows: 10,
        last_cols: 40,
        id,
        title: title.to_string(),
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

fn make_window(id: usize, name: &str, panes: Vec<crate::types::Pane>, active: usize) -> crate::types::Window {
    let n = panes.len();
    let root = if n == 1 {
        Node::Leaf(panes.into_iter().next().unwrap())
    } else {
        Node::Split {
            kind: LayoutKind::Vertical,
            sizes: vec![100 / n as u16; n],
            children: panes.into_iter().map(Node::Leaf).collect(),
        }
    };
    crate::types::Window {
        root,
        active_path: if n == 1 { vec![] } else { vec![active] },
        name: name.to_string(),
        id,
        area: ratatui::layout::Rect::new(0, 0, 40, 10),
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

/// Window 0 "editor" holds %1 titled "first task"; window 1 "shell" holds
/// %2 "two" and %3 "three", %3 active. Window 1 is the active window.
fn app() -> AppState {
    let mut app = AppState::new("demo".to_string());
    app.window_base_index = 0;
    app.pane_base_index = 0;
    app.windows.push(make_window(10, "editor", vec![make_pane(1, "first task")], 0));
    app.windows.push(make_window(11, "shell", vec![make_pane(2, "two"), make_pane(3, "three")], 1));
    app.active_idx = 1;
    app
}

fn rows(app: &AppState, fmt: &str) -> TreeRows {
    serde_json::from_str(&list_tree_rows_json(app, fmt, None).expect("json")).expect("TreeRows")
}

fn pane_cmd(app: &AppState, id: usize) -> String {
    crate::format::expand_format_for_pane_by_id("#{pane_current_command}", app, id)
}

#[test]
fn default_format_window_row_carries_the_single_pane_title() {
    let app = app();
    let r = rows(&app, WINDOW_TREE_DEFAULT_FORMAT);
    let flags0 = crate::format::window_raw_flags(&app, 0);
    assert_eq!(r.windows[0].text, format!("editor{}: \"first task\"", flags0));
}

#[test]
fn default_format_window_row_of_many_panes_has_no_title() {
    let app = app();
    let r = rows(&app, WINDOW_TREE_DEFAULT_FORMAT);
    assert_eq!(r.windows[1].text, "shell*");
}

#[test]
fn default_format_hides_a_title_equal_to_host_short() {
    let mut app = app();
    let host_short = crate::format::expand_format("#{host_short}", &app);
    assert!(!host_short.is_empty());
    crate::tree::find_pane_mut_by_id_global(&mut app, 1).unwrap().title = host_short;
    let r = rows(&app, WINDOW_TREE_DEFAULT_FORMAT);
    let flags0 = crate::format::window_raw_flags(&app, 0);
    assert_eq!(r.windows[0].text, format!("editor{}", flags0));
}

#[test]
fn default_format_pane_rows_carry_command_active_mark_and_title() {
    let app = app();
    let r = rows(&app, WINDOW_TREE_DEFAULT_FORMAT);
    let panes = &r.windows[1].panes;
    assert_eq!(panes.len(), 2);
    assert_eq!(panes[0].text, format!("{}: \"two\"", pane_cmd(&app, 2)));
    assert_eq!(panes[1].text, format!("{}*: \"three\"", pane_cmd(&app, 3)));
    assert_eq!((panes[0].idx, panes[1].idx), (0, 1));
}

#[test]
fn default_format_session_row_counts_windows_and_attachment() {
    let mut app = app();
    assert_eq!(rows(&app, WINDOW_TREE_DEFAULT_FORMAT).session, "2 windows");
    app.attached_clients = 1;
    assert_eq!(rows(&app, WINDOW_TREE_DEFAULT_FORMAT).session, "2 windows (attached)");
}

#[test]
fn custom_format_is_the_text_of_every_row() {
    let app = app();
    let r = rows(&app, "ROW<#{pane_title}>");
    // The session row and a window row read the active pane of the
    // session's current window / of that window, as tmux's format_defaults.
    assert_eq!(r.session, "ROW<three>");
    assert_eq!(r.windows[0].text, "ROW<first task>");
    assert_eq!(r.windows[1].text, "ROW<three>");
    assert_eq!(r.windows[1].panes[0].text, "ROW<two>");
    assert_eq!(r.windows[1].panes[1].text, "ROW<three>");
}

#[test]
fn format_type_variables_name_the_kind_of_row() {
    let app = app();
    let r = rows(&app, "#{session_format}#{window_format}#{pane_format}");
    assert_eq!(r.session, "100");
    assert_eq!(r.windows[0].text, "010");
    assert_eq!(r.windows[1].panes[0].text, "001");
}

#[test]
fn format_type_variables_keep_their_old_answer_outside_the_tree() {
    let app = app();
    assert_eq!(crate::format::expand_format("#{window_format}#{pane_format}", &app), "11");
}

#[test]
fn pane_row_names_follow_pane_base_index() {
    let mut app = app();
    app.pane_base_index = 1;
    let r = rows(&app, "x");
    let idx: Vec<usize> = r.windows[1].panes.iter().map(|p| p.idx).collect();
    assert_eq!(idx, vec![1, 2]);
}

#[test]
fn a_percent_in_the_format_is_not_strftime() {
    let app = app();
    assert_eq!(rows(&app, "100%d").windows[0].text, "100%d");
}

#[test]
fn plain_list_tree_stays_the_window_array() {
    let app = app();
    let v: Vec<WinTree> = serde_json::from_str(&list_tree_json(&app).unwrap()).unwrap();
    assert_eq!(v.len(), 2);
    assert!(v[0].text.is_empty());
}

// ---- client side --------------------------------------------------------

#[test]
fn the_request_line_carries_the_format_unchanged() {
    for fmt in [WINDOW_TREE_DEFAULT_FORMAT, "ROW<#{pane_title}>", "a 'b' \"c\" \\d; e"] {
        let line = crate::client::tree_rows_request(Some(fmt), None);
        assert!(line.ends_with('\n'));
        let words = crate::commands::parse_command_line(line.trim_end());
        assert_eq!(words, vec!["list-tree".to_string(), "-F".to_string(), fmt.to_string()], "{fmt}");
    }
    let words = crate::commands::parse_command_line(crate::client::tree_rows_request(None, None).trim_end());
    assert_eq!(words[2], WINDOW_TREE_DEFAULT_FORMAT);
}

#[test]
fn reply_parser_reads_rows_and_an_older_servers_array() {
    let app = app();
    let r = crate::client::parse_tree_rows(&list_tree_rows_json(&app, "x", None).unwrap()).unwrap();
    assert_eq!(r.session.as_deref(), Some("x"));
    assert_eq!(r.windows.len(), 2);
    let old = crate::client::parse_tree_rows(&list_tree_json(&app).unwrap()).unwrap();
    assert!(old.session.is_none());
    assert_eq!(old.windows.len(), 2);
    assert!(crate::client::parse_tree_rows("ERROR").is_none());
}

#[test]
fn row_label_is_name_colon_text_indented_by_depth() {
    assert_eq!(crate::client::tree_row_label(0, "demo", "2 windows (attached)"), "demo: 2 windows (attached)");
    assert_eq!(crate::client::tree_row_label(1, "0", "pwsh-: \"first task\""), "  0: pwsh-: \"first task\"");
    assert_eq!(crate::client::tree_row_label(2, "1", "pwsh*"), "    1: pwsh*");
}

#[test]
fn row_label_drops_style_directives() {
    assert_eq!(crate::client::tree_row_label(1, "0", "#[reverse]vim*M#[default]"), "  0: vim*M");
}

#[test]
fn kill_question_still_names_the_window_index() {
    let label = crate::client::tree_row_label(1, "3", "pwsh: \"a: b\"");
    assert_eq!(crate::client::chooser_kill_target(&label), "3");
}

// ---- -F plumbing ---------------------------------------------------------

#[test]
fn chooser_format_reads_the_f_flag() {
    use crate::choose_tree::chooser_format;
    assert_eq!(chooser_format(&["-w", "-F", "#{pane_title}"]), Some("#{pane_title}".to_string()));
    assert_eq!(chooser_format(&["-ZwF", "x y"]), Some("x y".to_string()));
    assert_eq!(chooser_format(&["-F#{a}"]), Some("#{a}".to_string()));
    assert_eq!(chooser_format(&["-F", "a", "-F", "b"]), Some("b".to_string()));
    assert_eq!(chooser_format(&["-Zw"]), None);
    assert_eq!(chooser_format(&["-w", "kill-window -t %%"]), None);
    // -F's value is not read as a template, nor the template as -F.
    assert_eq!(crate::choose_tree::chooser_template(&["-F", "x", "tmpl"]), Some("tmpl".to_string()));
}

#[test]
fn directive_carries_the_format_and_keeps_its_old_spelling_without_one() {
    use crate::choose_tree::{directive_line, directive_line_with_format, parse_directive, parse_directive_full, ChooserKind};
    assert_eq!(directive_line_with_format(ChooserKind::Tree, None, None), "CHOOSE-TREE");
    assert_eq!(directive_line_with_format(ChooserKind::Tree, Some("t"), None), directive_line(ChooserKind::Tree, Some("t")));
    let line = directive_line_with_format(ChooserKind::Tree, Some("kill-window -t '%%'"), Some("ROW<#{pane_title}>\n\"q\""));
    assert!(!line.contains('\n'));
    assert_eq!(
        parse_directive_full(&line),
        Some((ChooserKind::Tree, Some("kill-window -t '%%'".to_string()), Some("ROW<#{pane_title}>\n\"q\"".to_string())))
    );
    let line = directive_line_with_format(ChooserKind::Tree, None, Some("x"));
    assert_eq!(parse_directive_full(&line), Some((ChooserKind::Tree, None, Some("x".to_string()))));
    assert_eq!(parse_directive(&line), Some((ChooserKind::Tree, None)));
}

#[test]
fn a_bound_choose_tree_with_f_reaches_the_server_whole() {
    // Without the format the bare WindowChooser action would drop it.
    match crate::commands::parse_command_to_action("choose-tree -w -F '#{pane_title}'") {
        Some(crate::types::Action::Command(c)) => assert!(c.contains("-F")),
        other => panic!("expected a command, got {:?}", other.is_some()),
    }
}
