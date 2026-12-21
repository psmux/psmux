// The hooks and formats a shell's OSC 133 marks drive, as tmux 3.8's
// input_osc_133 (input.c:3266-3337) and format.c:2342-2425 have them. Each
// expectation was measured from tmux 3.8 in WSL: a pane that is not the
// active one prints the marks, and the hooks write `#{pane_id}` and
// `#{pane_command_status}` as they see them.
//
// The waiting events are one queue for the whole process, so every test here
// uses pane ids of its own and serves only the panes its server has.

use super::*;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ratatui::layout::Rect;

use crate::types::LayoutKind;
use crate::types::Node;

#[derive(Default)]
struct NullWriter;

impl crate::pane::PaneInputSink for NullWriter {}

impl std::io::Write for NullWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> { Ok(buf.len()) }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

fn make_pane(id: usize) -> crate::types::Pane {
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
        title: String::new(),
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

fn make_window(id: usize, panes: Vec<crate::types::Pane>, active: usize) -> crate::types::Window {
    let n = panes.len();
    crate::types::Window {
        root: Node::Split {
            kind: LayoutKind::Vertical,
            sizes: vec![100 / n as u16; n],
            children: panes.into_iter().map(Node::Leaf).collect(),
        },
        active_path: vec![active],
        name: format!("w{}", id),
        id,
        area: Rect::new(0, 0, 40, 10),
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

/// Window 0 (@`base`) holds pane `base`; window 1 (@`base + 1`) holds panes
/// `base + 1` and `base + 2`, the second active, and is the active window.
fn app(base: usize) -> AppState {
    let mut app = AppState::new("shell_events".to_string());
    app.window_base_index = 0;
    app.pane_base_index = 0;
    app.windows.push(make_window(base, vec![make_pane(base)], 0));
    app.windows.push(make_window(base + 1, vec![make_pane(base + 1), make_pane(base + 2)], 1));
    app.active_idx = 1;
    app
}

fn find(node: &Node, id: usize) -> Option<&crate::types::Pane> {
    match node {
        Node::Leaf(p) => (p.id == id).then_some(p),
        Node::Split { children, .. } => children.iter().find_map(|c| find(c, id)),
    }
}

fn pane(app: &AppState, id: usize) -> &crate::types::Pane {
    app.windows.iter().find_map(|w| find(&w.root, id)).expect("pane")
}

/// Feed `bytes` to pane `id` and queue the events it made, as the pane's
/// parser thread does.
fn print(app: &AppState, id: usize, bytes: &[u8]) {
    let events = {
        let mut term = pane(app, id).term.lock().unwrap();
        term.process(bytes);
        term.screen_mut().take_shell_events()
    };
    queue(id, events);
}

fn hook(app: &mut AppState, name: &str, cmd: &str) {
    app.hooks.insert(name.to_string(), vec![cmd.to_string()]);
}

fn user(app: &AppState, name: &str) -> String {
    app.global_session_user_options.get(name).cloned().unwrap_or_default()
}

fn active_pane_id(app: &AppState) -> Option<usize> {
    let w = &app.windows[app.active_idx];
    crate::tree::get_active_pane_id(&w.root, &w.active_path)
}

fn fmt(app: &AppState, id: usize, f: &str) -> String {
    crate::format::expand_format_for_pane_by_id(f, app, id)
}

#[test]
fn a_hook_sees_the_pane_the_mark_came_from() {
    // Measured: `printf '\033]133;D;3\007'` in %1 with %0 active; the hook
    // wrote pid=%1 st=[3].
    let mut a = app(9100);
    hook(&mut a, "pane-command-finished", "set -gF @seen '#{pane_id} #{pane_command_status} #{window_id}'");
    print(&a, 9101, b"\x1b]133;D;3\x07");
    assert!(serve(&mut a, crate::clipboard_read::has_pane));
    assert_eq!(user(&a, "@seen"), "%9101 3 @9101");
    // The focus goes back to where the user left it.
    assert_eq!(a.active_idx, 1);
    assert_eq!(active_pane_id(&a), Some(9102));
    // A pane in a window that is not the active one.
    hook(&mut a, "pane-shell-prompt", "set -gF @seen '#{pane_id} #{window_id}'");
    print(&a, 9100, b"\x1b]133;A\x07");
    assert!(serve(&mut a, crate::clipboard_read::has_pane));
    assert_eq!(user(&a, "@seen"), "%9100 @9100");
    assert_eq!(a.active_idx, 1);
    assert_eq!(active_pane_id(&a), Some(9102));
}

#[test]
fn each_kind_runs_its_hook_in_order() {
    // Measured: A, C and D gave pane-shell-prompt, pane-command-started and
    // pane-command-finished; N gave pane-shell-prompt; P, B and I none.
    let mut a = app(9200);
    hook(&mut a, "pane-shell-prompt", "set -ga @log p");
    hook(&mut a, "pane-command-started", "set -ga @log c");
    hook(&mut a, "pane-command-finished", "set -ga @log d");
    print(&a, 9202, b"\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07out\x1b]133;D;0\x07\x1b]133;P\x07\x1b]133;I\x07\x1b]133;N\x07");
    assert!(serve(&mut a, crate::clipboard_read::has_pane));
    assert_eq!(user(&a, "@log"), "pcdp");
}

#[test]
fn osc_633_runs_no_hook() {
    // Measured: tmux reads OSC 133 only; `633;D;1` changed nothing.
    let mut a = app(9300);
    hook(&mut a, "pane-command-finished", "set -ga @log d");
    print(&a, 9302, b"\x1b]633;A\x07\x1b]633;C\x07\x1b]633;D;1\x07");
    assert!(!serve(&mut a, crate::clipboard_read::has_pane));
    assert_eq!(user(&a, "@log"), "");
    assert_eq!(fmt(&a, 9302, "[#{pane_command_status}]"), "[]");
}

#[test]
fn without_the_hook_nothing_runs() {
    let mut a = app(9400);
    print(&a, 9401, b"\x1b]133;C\x07");
    assert!(!serve(&mut a, crate::clipboard_read::has_pane));
    // The event was taken all the same.
    hook(&mut a, "pane-command-started", "set -ga @log c");
    assert!(!serve(&mut a, crate::clipboard_read::has_pane));
    assert_eq!(user(&a, "@log"), "");
}

#[test]
fn a_pane_that_went_away_runs_nothing() {
    let mut a = app(9500);
    hook(&mut a, "pane-command-started", "set -ga @log c");
    queue(9599, vec![vt100::ShellEvent::CommandStarted]);
    assert!(!serve(&mut a, |_, id| id == 9599));
    assert_eq!(user(&a, "@log"), "");
}

#[test]
fn another_servers_panes_wait_until_dropped() {
    // Shared mode: each session serves its own panes, and drop_orphans
    // removes the events of panes none has.
    let mut a = app(9600);
    let mut b = app(9610);
    hook(&mut a, "pane-command-started", "set -ga @log a");
    hook(&mut b, "pane-command-started", "set -ga @log b");
    print(&b, 9611, b"\x1b]133;C\x07");
    queue(9699, vec![vt100::ShellEvent::CommandStarted]);
    assert!(!serve(&mut a, crate::clipboard_read::has_pane));
    drop_orphans(|id| id != 9699);
    assert!(serve(&mut b, crate::clipboard_read::has_pane));
    assert_eq!(user(&a, "@log"), "");
    assert_eq!(user(&b, "@log"), "b");
    let waiting = WAITING.lock().unwrap();
    assert!(!waiting.iter().any(|(id, _)| *id == 9699 || *id == 9611));
}

#[test]
fn a_pane_holds_a_bounded_number_of_events() {
    let mut a = app(9700);
    hook(&mut a, "pane-shell-prompt", "set -ga @log x");
    // More marks in one write than the screen keeps.
    let burst = b"\x1b]133;A\x07".repeat(vt100::MAX_SHELL_EVENTS + 10);
    print(&a, 9701, &burst);
    // And more again, queued behind them before the server serves.
    print(&a, 9701, &burst);
    assert!(serve(&mut a, crate::clipboard_read::has_pane));
    assert_eq!(user(&a, "@log").len(), vt100::MAX_SHELL_EVENTS);
}

#[test]
fn the_formats_follow_the_marks() {
    // Measured, on a fresh pane, after A, after C, a second later, after
    // D;3, after RIS during a command:
    //   st=[] run=[0] dur=[] start=[] end=[] prompt=[]
    //   prompt=[set]
    //   st=[] run=[1] start=[set] end=[]
    //   dur grows
    //   st=[3] run=[0] end=[set]
    //   st=[] run=[1] start=[set] (RIS keeps it)
    let a = app(9800);
    let f = "st=[#{pane_command_status}] run=[#{pane_command_running}] dur=[#{pane_command_duration}] \
             start=[#{?pane_command_start_time,set,}] end=[#{?pane_command_end_time,set,}] \
             prompt=[#{?pane_last_prompt_time,set,}]";
    assert_eq!(fmt(&a, 9801, f), "st=[] run=[0] dur=[] start=[] end=[] prompt=[]");
    print(&a, 9801, b"\x1b]133;A\x07");
    assert_eq!(fmt(&a, 9801, f), "st=[] run=[0] dur=[] start=[] end=[] prompt=[set]");
    // Another pane's marks are its own.
    assert_eq!(fmt(&a, 9802, f), "st=[] run=[0] dur=[] start=[] end=[] prompt=[]");
    print(&a, 9801, b"\x1b]133;C\x07");
    assert_eq!(fmt(&a, 9801, f), "st=[] run=[1] dur=[0] start=[set] end=[] prompt=[set]");
    print(&a, 9801, b"\x1b]133;D;3\x07");
    assert_eq!(fmt(&a, 9801, f), "st=[3] run=[0] dur=[0] start=[set] end=[set] prompt=[set]");
    print(&a, 9801, b"\x1b]133;C\x07\x1bc");
    assert_eq!(fmt(&a, 9801, f), "st=[] run=[1] dur=[0] start=[set] end=[] prompt=[set]");
    // The times are seconds since the epoch, so `t:` reads them.
    let now = jiff::Timestamp::now().as_second();
    let start: i64 = fmt(&a, 9801, "#{pane_command_start_time}").parse().unwrap();
    assert!((now - 2..=now).contains(&start), "{start} near {now}");
    assert!(!fmt(&a, 9801, "#{t:pane_command_start_time}").is_empty());
    // The events of this test, taken so they do not stay in the queue.
    let mut a = a;
    serve(&mut a, crate::clipboard_read::has_pane);
}
