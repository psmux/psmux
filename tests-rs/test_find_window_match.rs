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

// ---- the filtered window tree -------------------------------------------

/// The tree the client keeps for `args`, `session: window/panes ...`, and
/// whether the filter matched. The session "side" holds one window, delta.
fn tree(args: &[&str]) -> (bool, Vec<String>) {
    let find = FindWindow::parse(args).unwrap();
    let mut side = AppState::new("side".to_string());
    side.window_base_index = 0;
    side.windows.push(window(0, "delta", vec![pane(5, "t5", "Needle too")]));
    let reply = |app: &AppState| {
        crate::client::parse_tree_rows(&crate::util::list_tree_rows_json(app, "x", Some(&find)).unwrap()).unwrap()
    };
    let mut sessions = vec![("find".to_string(), reply(&app())), ("side".to_string(), reply(&side))];
    let matched = crate::client::keep_matching_rows(&mut sessions);
    let rows = sessions
        .iter()
        .map(|(name, r)| {
            let wins: Vec<String> = r
                .windows
                .iter()
                .map(|w| format!("{}/{}", w.name, w.panes.iter().map(|p| p.id.to_string()).collect::<Vec<_>>().join(",")))
                .collect();
            format!("{name}: {}", wins.join(" "))
        })
        .collect();
    (matched, rows)
}

#[test]
fn the_tree_keeps_the_matching_panes_of_every_session() {
    assert_eq!(tree(&["Needle"]), (true, vec!["find: alpha/1".to_string(), "side: delta/5".to_string()]));
    assert_eq!(tree(&["otherpane"]), (true, vec!["find: Beta/4".to_string()]), "only the pane that matches");
    assert_eq!(tree(&["-N", "Beta"]), (true, vec!["find: Beta/3,4".to_string()]), "a name matches for every pane");
}

#[test]
fn the_tree_stays_whole_when_nothing_matches() {
    let whole = vec!["find: alpha/1 my logs/2 Beta/3,4".to_string(), "side: delta/5".to_string()];
    assert_eq!(tree(&["nowhere"]), (false, whole.clone()));
    assert_eq!(tree(&["-r", "("]), (false, whole), "not a regular expression");
}

#[test]
fn the_pattern_reaches_the_client_and_every_server_unchanged() {
    for pattern in ["my logs", r"C:\Users\x\", r#"a "b" 'c'"#, "x; y \\;", "a;", "#{pane_id} %% %1", "\u{4e2d}", "-M", "a\nb"] {
        let find = FindWindow::parse(&["-Ci", "--", pattern]).unwrap();
        let line = crate::choose_tree::find_directive_line(&find);
        assert!(!line.contains('\n'));
        assert_eq!(crate::choose_tree::directive_find(&line).as_ref(), Some(&find), "{line}");
        let (kind, template, format, expand) = crate::choose_tree::parse_directive_opts(&line).unwrap();
        assert_eq!((kind, template, format, expand), (crate::choose_tree::ChooserKind::Tree, None, None, true));

        let request = crate::client::tree_rows_request(None, Some(&find));
        assert_eq!(request.matches('\n').count(), 1);
        let words = crate::commands::parse_command_line(request.trim_end());
        assert_eq!(words.len(), 5, "{request}");
        assert_eq!(words[3], "-M");
        assert_eq!(serde_json::from_str::<FindWindow>(&words[4]).unwrap(), find, "{request}");
    }
}

#[test]
fn choose_tree_directives_carry_no_find() {
    for line in ["CHOOSE-TREE", "CHOOSE-TREE \"kill-window\"", "CHOOSE-TREE {\"expand\":true}", "CHOOSE-SESSION"] {
        assert!(crate::choose_tree::directive_find(line).is_none(), "{line}");
    }
}

#[test]
fn run_inside_a_server_it_opens_the_tree_on_the_client() {
    // A hook, a menu or a copy mode binding.
    let client = 0xF14D_0001;
    let rx = crate::types::register_directive_capture(client);
    let mut app = app();
    app.control_port = Some(1);
    app.latest_client_id = Some(client);
    crate::commands::execute_command_string(&mut app, "find-window -N 'my logs'").unwrap();
    let line = rx.try_recv();
    crate::types::remove_directive_channel(client);
    let find = crate::choose_tree::directive_find(&line.expect("a directive")).expect("a find-window");
    assert_eq!(find, FindWindow::parse(&["-N", "my logs"]).unwrap());
    assert!(matches!(app.mode, crate::types::Mode::Passthrough));
}
