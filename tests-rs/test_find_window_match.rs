// find-window matched window names only and ignored -C -N -T -i -r. tmux
// (cmd-find-window.c) matches the visible text, the window name and the pane
// title of every pane. Expected results were measured on tmux 3.4. No server
// and no child process is started: the panes are proxy panes fed by hand.

use super::*;
use crate::types::{LayoutKind, Node, Window};
use std::net::{TcpListener, TcpStream};

fn socket() -> TcpStream {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let stream = TcpStream::connect(listener.local_addr().unwrap()).expect("connect");
    let _ = listener.accept().expect("accept");
    stream
}

fn pane(id: usize, title: &str, text: &str) -> Node {
    let pane = crate::proxy_pane::create_proxy_pane(
        socket(), socket(), "127.0.0.1:1".into(), "key".into(), "src".into(),
        id as u64, None, title.into(), 6, 40, id, None,
    )
    .expect("proxy pane");
    pane.term.lock().unwrap().process(text.as_bytes());
    Node::Leaf(pane)
}

fn window(id: usize, name: &str, panes: Vec<Node>) -> Window {
    Window {
        root: Node::Split { kind: LayoutKind::Horizontal, sizes: vec![1; panes.len()], children: panes },
        active_path: vec![0],
        name: name.into(),
        id,
        area: ratatui::layout::Rect::new(0, 0, 80, 6),
        window_size: None,
        window_options: Default::default(),
        activity_flag: false,
        bell_flag: false,
        silence_flag: false,
        last_output_time: std::time::Instant::now(),
        last_seen_version: 0,
        manual_rename: true,
        layout_index: 0,
        pane_mru: vec![],
        zoom_saved: None,
        linked_from: None,
        floating: Vec::new(),
        floating_focus: None,
    }
}

fn app() -> AppState {
    let mut app = AppState::new("find".to_string());
    app.window_base_index = 0;
    app.windows.push(window(0, "alpha", vec![pane(1, "t1", "Needle in text\r\n\u{4e2d}\u{6587} wide")]));
    app.windows.push(window(1, "my logs", vec![pane(2, "titleword", "second")]));
    app.windows.push(window(2, "Beta", vec![pane(3, "t3", "third"), pane(4, "t4", "otherpane")]));
    app
}

/// The indexes find-window lists, as "0 2".
fn found(args: &[&str]) -> String {
    let listing = FindWindow::parse(args).unwrap().listing(&app());
    listing.lines().map(|l| l.split(':').next().unwrap()).collect::<Vec<_>>().join(" ")
}

#[test]
fn text_name_and_title_of_every_pane_match_by_default() {
    assert_eq!(found(&["Needle"]), "0");
    assert_eq!(found(&["otherpane"]), "2", "a pane that is not active counts");
    assert_eq!(found(&["Beta"]), "2");
    assert_eq!(found(&["titleword"]), "1");
    assert_eq!(found(&["nowhere"]), "");
}

#[test]
fn a_window_is_listed_once_however_many_panes_match() {
    assert_eq!(FindWindow::parse(&["t"]).unwrap().listing(&app()).matches("Beta").count(), 1);
}

#[test]
fn c_n_and_t_pick_what_is_matched() {
    assert_eq!(found(&["-N", "Needle"]), "");
    assert_eq!(found(&["-C", "Needle"]), "0");
    assert_eq!(found(&["-C", "Beta"]), "");
    assert_eq!(found(&["-T", "titleword"]), "1");
    assert_eq!(found(&["-T", "Beta"]), "");
    assert_eq!(found(&["-CN", "titleword"]), "");
}

#[test]
fn i_ignores_case_and_r_is_a_regular_expression() {
    assert_eq!(found(&["beta"]), "");
    assert_eq!(found(&["-i", "beta"]), "2");
    assert_eq!(found(&["-Nr", "^my l.gs$"]), "1");
    assert_eq!(found(&["-N", "^my l.gs$"]), "");
    assert_eq!(found(&["-Nri", "^BETA$"]), "2");
    assert_eq!(found(&["-Cr", "text$"]), "0", "a row ends at its last text");
    assert_eq!(found(&["-r", "("]), "", "not a regular expression");
}

#[test]
fn wildcards_spaces_and_wide_characters() {
    assert_eq!(found(&["Need*text"]), "0");
    assert_eq!(found(&["my logs"]), "1");
    assert_eq!(found(&["my nothing"]), "");
    assert_eq!(found(&["\u{4e2d}\u{6587} wide"]), "0");
}

#[test]
fn a_pane_in_copy_mode_is_searched_on_its_live_screen() {
    // tmux 3.4: text printed behind copy mode is found, text only the copy
    // mode view shows is not.
    let mut app = app();
    let Node::Split { children, .. } = &mut app.windows[1].root else { unreachable!() };
    let Node::Leaf(pane) = &mut children[0] else { unreachable!() };
    let mut live = vt100::Parser::new(6, 40, 0);
    live.process(b"LATETEXT");
    pane.live_term = Some(std::sync::Arc::new(std::sync::Mutex::new(live)));
    let lists = |pattern| !FindWindow::parse(&["-C", pattern]).unwrap().listing(&app).is_empty();
    assert!(lists("LATETEXT"));
    assert!(!lists("second"));
}

#[test]
fn a_floating_pane_counts() {
    let mut app = app();
    let Node::Leaf(pane) = pane(9, "floattitle", "floattext") else { unreachable!() };
    app.windows[0].floating.push(crate::types::FloatingPane {
        pane, x: 0, y: 0, w: 20, h: 5, border: String::new(), id: 9, title: String::new(), position: None, styles: Default::default(),
    });
    for args in [["-C", "floattext"], ["-T", "floattitle"]] {
        assert_eq!(FindWindow::parse(&args).unwrap().listing(&app), "0: alpha []\n", "{args:?}");
    }
}

#[test]
fn an_unknown_flag_is_refused() {
    assert_eq!(FindWindow::parse(&["-x", "Beta"]).unwrap_err(), "unknown flag -x");
    assert_eq!(FindWindow::parse(&["-Nh", "Beta"]).unwrap_err(), "unknown flag -h");
    assert_eq!(FindWindow::parse(&["-"]).unwrap().pattern, "-");
}

#[test]
fn the_target_is_skipped_and_one_pattern_is_needed() {
    let plain = FindWindow::parse(&["zz"]).unwrap();
    assert_eq!(FindWindow::parse(&["-Z", "-t", "s:1", "zz"]).unwrap(), plain);
    assert_eq!(FindWindow::parse(&["--", "-C"]).unwrap().pattern, "-C");
    assert!(FindWindow::parse::<&str>(&[]).unwrap_err().starts_with("too few arguments"));
    assert!(FindWindow::parse(&["a", "b"]).unwrap_err().starts_with("too many arguments"));
}
