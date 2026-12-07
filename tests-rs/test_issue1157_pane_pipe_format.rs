// Issue #1157: `#{pane_pipe}` was hardcoded to "0", so nothing could tell a
// piped pane from an unpiped one.
//
// MEASURED on master 05764f18 in a clean Windows 11 VM, `-L r24fmtrepro`:
//
//   before pipe-pane               : display -p '#{pane_pipe}' -> 0
//   pipe-pane -o 'findstr "^" > f' : display -p -> 0, list-panes -F -> 0
//   after pipe-pane (stop)         : 0
//
// TMUX PARITY.  format.c format_cb_pane_pipe returns "1" while
// `wp->pipe_fd != -1` and "0" otherwise; format_cb_pane_pipe_pid gives the
// pipe command's pid while piped and nothing otherwise.  In psmux the live
// pipes are app.pipe_panes, one entry per piped pane.

use crate::types::{AppState, Node, Pane, PipePaneState, Window};
use std::net::{TcpListener, TcpStream};

const PANE_A: usize = 1157;
const PANE_B: usize = 1158;

fn tcp_pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let addr = listener.local_addr().expect("listener addr");
    let accept_thr = std::thread::spawn(move || listener.accept().expect("accept").0);
    let client = TcpStream::connect(addr).expect("connect");
    let server = accept_thr.join().expect("join accept thread");
    (client, server)
}

fn make_pane(id: usize) -> (Pane, TcpStream, TcpStream) {
    let (reader, reader_peer) = tcp_pair();
    let (writer, peer) = tcp_pair();
    let pane = crate::proxy_pane::create_proxy_pane(
        reader, writer, "127.0.0.1:1".to_string(), "test-key".to_string(),
        "test-session".to_string(), id as u64, None, format!("pane-{id}"), 8, 40, id, None,
    )
    .expect("create proxy pane");
    (pane, peer, reader_peer)
}

fn window(root: Node, id: usize, mru: Vec<usize>, area: ratatui::layout::Rect) -> Window {
    Window {
        root,
        active_path: vec![],
        name: format!("w{id}"),
        id,
        area,
        window_size: None,
        window_options: Default::default(),
        activity_flag: false,
        bell_flag: false,
        silence_flag: false,
        last_output_time: std::time::Instant::now(),
        last_seen_version: 0,
        manual_rename: false,
        layout_index: 0,
        pane_mru: mru,
        zoom_saved: None,
        linked_from: None,
        floating: Vec::new(),
        floating_focus: None,
    }
}

/// Two windows with one pane each, so a pipe on one pane must not leak into
/// the other's `#{pane_pipe}`.
fn app_with_two_panes() -> (AppState, Vec<TcpStream>) {
    let (a, pa, ra) = make_pane(PANE_A);
    let (b, pb, rb) = make_pane(PANE_B);
    let mut app = AppState::new("i1157".to_string());
    app.window_base_index = 0;
    let area = app.client_area;
    app.windows.push(window(Node::Leaf(a), 0, vec![PANE_A], area));
    app.windows.push(window(Node::Leaf(b), 1, vec![PANE_B], area));
    app.active_idx = 0;
    (app, vec![pa, ra, pb, rb])
}

fn pipe(pane_id: usize, process: Option<std::process::Child>) -> PipePaneState {
    PipePaneState { pane_id, process, input: None, pending: None, output: None }
}

fn list_panes(app: &AppState, win_idx: usize) -> String {
    super::format_list_panes(app, "#{pane_id}=#{pane_pipe}", win_idx)
}

#[test]
fn pane_pipe_is_zero_without_a_pipe() {
    let (app, _keep) = app_with_two_panes();
    assert_eq!(super::expand_format("#{pane_pipe}", &app), "0");
    assert_eq!(super::expand_format("[#{pane_pipe_pid}]", &app), "[]");
}

#[test]
fn pane_pipe_is_one_while_the_active_pane_is_piped() {
    let (mut app, _keep) = app_with_two_panes();
    app.pipe_panes.push(pipe(PANE_A, None));
    assert_eq!(super::expand_format("#{pane_pipe}", &app), "1");
    assert_eq!(
        super::expand_format("#{?pane_pipe,piped,plain}", &app),
        "piped",
        "the conditional form a status line uses"
    );
    // Window 1's pane is not piped.
    app.active_idx = 1;
    assert_eq!(super::expand_format("#{pane_pipe}", &app), "0");
}

#[test]
fn pane_pipe_drops_back_to_zero_when_the_pipe_is_removed() {
    let (mut app, _keep) = app_with_two_panes();
    app.pipe_panes.push(pipe(PANE_A, None));
    assert_eq!(super::expand_format("#{pane_pipe}", &app), "1");
    app.pipe_panes.clear();
    assert_eq!(super::expand_format("#{pane_pipe}", &app), "0");
}

#[test]
fn list_panes_reports_each_pane_separately() {
    let (mut app, _keep) = app_with_two_panes();
    app.pipe_panes.push(pipe(PANE_B, None));
    assert_eq!(list_panes(&app, 1).trim(), format!("%{PANE_B}=1"));
    assert_eq!(list_panes(&app, 0).trim(), format!("%{PANE_A}=0"));
}

#[test]
fn pane_pipe_pid_is_the_pipe_commands_pid() {
    let (mut app, _keep) = app_with_two_panes();
    let child = std::process::Command::new("cmd.exe")
        .args(["/c", "exit", "0"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn cmd.exe");
    let pid = child.id();
    app.pipe_panes.push(pipe(PANE_A, Some(child)));
    assert_eq!(super::expand_format("#{pane_pipe_pid}", &app), pid.to_string());
}
