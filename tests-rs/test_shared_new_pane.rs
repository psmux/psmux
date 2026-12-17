// r27 (#767 in shared mode): a shared server refused new-pane. The router
// answered a one shot `new-pane` with `unknown command`, and the shared
// dispatch had no NewFloat arm, so an attached client's `prefix *` only put
// "not supported in shared server mode yet: new-pane" on the status line. A
// script's `new-pane -P` got the error text back as its pane id and every
// floating pane suite failed in shared mode. These tests drive the router and
// the real shared dispatch over bare AppStates holding a process less pane.

use super::*;
use crate::types::{Node, Pane, Window};

fn window_with(pane: Pane, id: usize) -> Window {
    let pid = pane.id;
    Window {
        root: Node::Leaf(pane),
        active_path: vec![],
        name: "w".into(),
        id,
        area: ratatui::layout::Rect { x: 0, y: 0, width: 100, height: 30 },
        window_size: None,
        window_options: Default::default(),
        activity_flag: false,
        bell_flag: false,
        silence_flag: false,
        last_output_time: std::time::Instant::now(),
        last_seen_version: 0,
        manual_rename: false,
        layout_index: 0,
        pane_mru: vec![pid],
        zoom_saved: None,
        linked_from: None,
        floating: Vec::new(),
        floating_focus: None,
    }
}

/// A session with one window holding one process less tiled pane, the pane
/// and window ids taken from the server wide counters. None when a pseudo
/// console cannot be opened, so the test is skipped instead.
fn session(name: &str, ids: &mut ServerIds) -> Option<Session> {
    let mut app = AppState::new(name.to_string());
    app.socket_name = Some("tnewpane".to_string());
    app.last_window_area = ratatui::layout::Rect { x: 0, y: 0, width: 100, height: 30 };
    let pane = crate::popup::create_empty_pane(30, 100, ids.alloc_pane())?;
    app.windows.push(window_with(pane, ids.alloc_window()));
    app.active_idx = 0;
    let aliases = app.command_aliases.clone();
    Some(Session {
        app,
        lp: SessionLoop::new(aliases),
        cwd: None,
        port: 0,
        stop: Arc::new(AtomicBool::new(false)),
        _guard: None,
    })
}

fn send(s: &mut Session, ids: &mut ServerIds, ns: &Option<String>, req: CtrlReq) {
    let pty_system = portable_pty::native_pty_system();
    let flow = run_request(s, ids, &mut crate::server::shared::buffers::ServerBuffers::new(), ns, |app, lp| {
        crate::server::shared::dispatch::dispatch(app, lp, req, &*pty_system)
    });
    assert_eq!(flow, Flow::Continue);
}

fn new_float(detached: bool, resp: Option<std::sync::mpsc::Sender<String>>) -> CtrlReq {
    CtrlReq::NewFloat {
        command: String::new(),
        x: Some(10),
        y: Some(5),
        w: Some(40),
        h: Some(12),
        border: String::new(),
        title: Some("fl".to_string()),
        start_dir: None,
        detached,
        empty: true,
        resp,
        extra: Default::default(),
    }
}

#[test]
fn the_router_serves_new_pane_and_its_alias() {
    use crate::server::shared::router::{first_unsupported, is_supported};
    assert!(is_supported("new-pane"), "BUG: the shared router refuses new-pane");
    assert!(is_supported("newp"));
    assert_eq!(first_unsupported("new-pane -d -P -F '#{pane_id}' -- cmd.exe /q /k"), None);
    assert_eq!(first_unsupported("new-pane -x 40 -y 12 -X 10 -Y 5 ; list-panes"), None);
}

#[test]
fn new_pane_makes_a_float_with_a_server_wide_id_in_the_requesting_session() {
    let _lock = crate::util::lock_test_env();
    let ns = Some("tnewpane".to_string());
    let mut ids = ServerIds::new();
    let Some(mut a) = session("A", &mut ids) else { return };
    let Some(mut b) = session("B", &mut ids) else { return };
    // A holds %1, B holds %2: the next pane id of the server is %3.
    assert_eq!(ids.next_pane(), 3);

    let (tx, rx) = std::sync::mpsc::channel();
    send(&mut a, &mut ids, &ns, new_float(false, Some(tx)));
    let printed = rx.try_recv().expect("BUG: no NewFloat arm, the reply channel was dropped");
    assert_eq!(printed, "%3", "-P prints the server wide id");
    let win = &a.app.windows[0];
    assert_eq!(win.floating.len(), 1, "A has the float");
    let fp = &win.floating[0];
    assert_eq!((fp.id, fp.x, fp.y, fp.w, fp.h), (3, 10, 5, 40, 12));
    assert_eq!(fp.title, "fl");
    assert_eq!(fp.border, "single");
    assert_eq!(win.floating_focus, Some(0), "a float made without -d takes the focus");
    assert!(b.app.windows[0].floating.is_empty(), "B is untouched");
    assert_eq!(ids.next_pane(), 4, "the counter was taken back");

    // -d leaves the focus where it was; the id is still server wide when B
    // makes one after A.
    let (tx, rx) = std::sync::mpsc::channel();
    send(&mut b, &mut ids, &ns, new_float(true, Some(tx)));
    assert_eq!(rx.try_recv().as_deref(), Ok("%4"));
    assert_eq!(b.app.windows[0].floating.len(), 1);
    assert_eq!(b.app.windows[0].floating_focus, None, "-d keeps the focus on the tiled pane");
}
