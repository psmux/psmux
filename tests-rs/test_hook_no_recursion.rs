// A hook's commands fire no hooks (tmux CMDQ_STATE_NOHOOKS: hooks.c
// hooks_insert gives them that state, cmd-queue.c cmdq_insert_hook and
// hooks_event_cb skip every hook while such a command runs). psmux sends many
// of a hook's commands to a server over TCP, where they used to arrive as a
// fresh client's and fired hooks again: `set-hook -g after-rename-session
// 'rename-session x'` ran about a thousand times for one rename (r28).
//
// These drive the pieces without a psmux server or a shell: the thread scope,
// the wire header a hook's line carries, the handler that wraps such a
// connection's requests in CtrlReq::NoHooks, and the shared router reading
// past the header. Registered from src/commands.rs.

use super::*;
use std::io::{BufRead, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::mpsc;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::types::CtrlReq;

fn app_with_hook(event: &str, cmd: &str) -> AppState {
    let mut app = AppState::new("hooknorec".to_string());
    app.hooks.insert(event.to_string(), vec![cmd.to_string()]);
    app
}

fn status(app: &AppState) -> Option<String> {
    app.status_message.as_ref().map(|(m, ..)| m.clone())
}

#[test]
fn scope_nests_and_ends_on_drop() {
    assert!(!hooks_suppressed());
    {
        let _a = NoHooksScope::enter();
        assert!(hooks_suppressed());
        {
            let _b = NoHooksScope::enter();
            assert!(hooks_suppressed());
        }
        assert!(hooks_suppressed(), "leaving the inner scope ended the outer one");
    }
    assert!(!hooks_suppressed());
}

#[test]
fn scope_is_per_thread() {
    let _a = NoHooksScope::enter();
    let other = std::thread::spawn(hooks_suppressed).join().unwrap();
    assert!(!other, "a scope on one thread suppressed hooks on another");
}

#[test]
fn a_hook_runs_outside_a_scope() {
    let mut app = app_with_hook("after-rename-window", "display-message fired");
    fire_hooks(&mut app, "after-rename-window");
    assert_eq!(status(&app).as_deref(), Some("fired"));
    let mut app = app_with_hook("after-rename-window", "display-message fired");
    let cmds = app.hooks.get("after-rename-window").cloned().unwrap();
    run_hook_commands(&mut app, &cmds);
    assert_eq!(status(&app).as_deref(), Some("fired"));
    assert_eq!(app.hook_depth, 0);
    assert!(!hooks_suppressed());
}

#[test]
fn no_hook_fires_inside_a_scope() {
    let _scope = NoHooksScope::enter();
    let mut app = app_with_hook("after-rename-window", "display-message fired");
    fire_hooks(&mut app, "after-rename-window");
    assert_eq!(status(&app), None, "fire_hooks ran a hook inside a hook");
    let cmds = app.hooks.get("after-rename-window").cloned().unwrap();
    run_hook_commands(&mut app, &cmds);
    assert_eq!(status(&app), None, "run_hook_commands ran a hook inside a hook");
}

#[test]
fn the_header_is_written_only_inside_a_scope() {
    let mut out = Vec::new();
    write_nohooks_header(&mut out);
    assert!(out.is_empty());
    assert_eq!(nohooks_header(), "");
    let _scope = NoHooksScope::enter();
    write_nohooks_header(&mut out);
    assert_eq!(out, b"NOHOOKS\n");
    assert_eq!(nohooks_header(), "NOHOOKS\n");
}

/// What `send_control_to_port` puts on the wire, read by a bare listener.
fn wire_of_send_control(in_scope: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let reader = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut got = Vec::new();
        let mut buf = [0u8; 256];
        while !got.ends_with(b"rename-session x\n") {
            match s.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
            }
        }
        let _ = s.write_all(b"OK\n");
        String::from_utf8(got).unwrap()
    });
    {
        let _scope = in_scope.then(NoHooksScope::enter);
        crate::session::send_control_to_port(port, "rename-session x\n", "k1").unwrap();
    }
    reader.join().unwrap()
}

#[test]
fn a_hooks_line_to_a_server_port_carries_the_header() {
    assert_eq!(wire_of_send_control(true), "AUTH k1\nNOHOOKS\nrename-session x\n");
    assert_eq!(wire_of_send_control(false), "AUTH k1\nrename-session x\n");
}

/// The requests the connection handler sends for `lines` after AUTH, as
/// (wrapped in NoHooks, inner request is SetPaneTitle with this title).
fn handler_requests(lines: &[&str]) -> Vec<(bool, Option<String>)> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel::<CtrlReq>();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        crate::server::connection::handle_connection(stream, tx, "khook", Arc::new(RwLock::new(Default::default())));
        let _ = done_tx.send(());
    });
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
    stream.write_all(b"AUTH khook\n").unwrap();
    let mut reply = String::new();
    reader.read_line(&mut reply).unwrap();
    assert_eq!(reply, "OK\n");
    for line in lines {
        write!(stream, "{line}\n").unwrap();
    }
    stream.shutdown(Shutdown::Write).unwrap();
    let mut sink = Vec::new();
    let _ = reader.read_to_end(&mut sink);
    assert!(done_rx.recv_timeout(Duration::from_secs(10)).is_ok(), "the handler did not return");
    let mut out = Vec::new();
    while let Ok(req) = rx.recv_timeout(Duration::from_millis(500)) {
        let (wrapped, inner) = match req {
            CtrlReq::NoHooks(inner) => (true, *inner),
            other => (false, other),
        };
        let title = match inner {
            CtrlReq::SetPaneTitle(t) => Some(t),
            _ => None,
        };
        out.push((wrapped, title));
    }
    out
}

#[test]
fn a_nohooks_connection_wraps_every_request() {
    let got = handler_requests(&["NOHOOKS", "set-pane-title A \\; set-pane-title B"]);
    let titles: Vec<_> = got.iter().filter_map(|(_, t)| t.clone()).collect();
    assert_eq!(titles, vec!["A", "B"], "the list did not run, or not in order: {got:?}");
    assert!(got.iter().all(|(wrapped, _)| *wrapped), "a request went out with hooks on: {got:?}");
}

#[test]
fn an_ordinary_connection_wraps_nothing() {
    let got = handler_requests(&["set-pane-title A"]);
    assert_eq!(got.iter().filter_map(|(_, t)| t.clone()).collect::<Vec<_>>(), vec!["A"]);
    assert!(got.iter().all(|(wrapped, _)| !*wrapped), "an ordinary client lost its hooks: {got:?}");
}

#[test]
fn holding_behind_a_paste_sees_through_the_wrapper() {
    let frame = CtrlReq::NoHooks(Box::new(CtrlReq::PtyWake));
    assert!(!crate::server::holds_behind_paste(&frame));
    let cmd = CtrlReq::NoHooks(Box::new(CtrlReq::SetPaneTitle("x".into())));
    assert!(crate::server::holds_behind_paste(&cmd));
}

#[test]
fn the_shared_router_reads_the_command_after_the_header() {
    use crate::server::shared::router::{parse_opening, Opening};
    assert_eq!(
        parse_opening(b"AUTH k\nNOHOOKS\nrename-session -t a b\n"),
        Opening::Command { key: "k".into(), line: "rename-session -t a b".into(), lines: 3 }
    );
    assert_eq!(
        parse_opening(b"AUTH k\nNOHOOKS\nTARGET a:0\nrename-window x\n"),
        Opening::Command { key: "k".into(), line: "rename-window x".into(), lines: 4 }
    );
    assert_eq!(parse_opening(b"AUTH k\nNOHOOKS\n"), Opening::Undecided);
}
