// shared: requests an attached client sends on its persistent connection
// (a binding, the prompt, a menu) that the shared dispatch dropped without a
// word, so prefix ] or a buffer command did nothing in shared mode. The
// session local ones are now copied from run_server; the rest put a status
// message on the session's clients. No server, socket or pane is started:
// the sessions are bare AppStates.

use super::*;
use std::sync::mpsc;

fn session(name: &str) -> Session {
    let mut app = AppState::new(name.to_string());
    app.socket_name = Some("tdrops".to_string());
    let aliases = app.command_aliases.clone();
    Session {
        app,
        lp: SessionLoop::new(aliases),
        cwd: None,
        port: 0,
        stop: Arc::new(AtomicBool::new(false)),
        _guard: None,
    }
}

struct EnvBack(Option<String>);
impl Drop for EnvBack {
    fn drop(&mut self) {
        match self.0.take() {
            Some(v) => std::env::set_var("PSMUX_TARGET_SESSION", v),
            None => std::env::remove_var("PSMUX_TARGET_SESSION"),
        }
    }
}

fn send(s: &mut Session, ids: &mut ServerIds, ns: &Option<String>, req: CtrlReq) {
    send_b(s, ids, &mut ServerBuffers::new(), ns, req)
}

fn send_b(s: &mut Session, ids: &mut ServerIds, bufs: &mut ServerBuffers, ns: &Option<String>, req: CtrlReq) {
    let pty_system = portable_pty::native_pty_system();
    let flow = run_request(s, ids, bufs, ns, |app, lp| {
        crate::server::shared::dispatch::dispatch(app, lp, req, &*pty_system)
    });
    assert_eq!(flow, Flow::Continue);
}

fn status(app: &AppState) -> Option<String> {
    app.status_message.as_ref().map(|(m, _, _)| m.clone())
}

#[test]
fn named_buffers_are_set_appended_listed_and_deleted_server_wide() {
    let _lock = crate::util::lock_test_env();
    let _back = EnvBack(std::env::var("PSMUX_TARGET_SESSION").ok());
    let ns = Some("tdrops".to_string());
    let mut ids = ServerIds::new();
    let mut bufs = ServerBuffers::new();
    let mut a = session("A");
    let mut b = session("B");
    send_b(&mut a, &mut ids, &mut bufs, &ns, CtrlReq::SetNamedBuffer("nb".into(), "one".into()));
    assert_eq!(bufs.get("nb"), Some("one"),
        "BUG: shared dispatch dropped SetNamedBuffer (set-buffer -b)");
    send_b(&mut a, &mut ids, &mut bufs, &ns, CtrlReq::AppendNamedBuffer("nb".into(), "two".into()));
    assert_eq!(bufs.get("nb"), Some("onetwo"), "set-buffer -a appends");
    assert_eq!(b.app.paste_get("nb"), None, "outside a request a session holds no buffer of its own");

    let (tx, rx) = mpsc::channel();
    send_b(&mut a, &mut ids, &mut bufs, &ns, CtrlReq::ListBuffers(tx));
    let listing = rx.try_recv().expect("BUG: list-buffers got no reply");
    assert!(listing.contains("nb"), "{listing}");

    let (tx, rx) = mpsc::channel();
    send_b(&mut a, &mut ids, &mut bufs, &ns, CtrlReq::DeleteNamedBuffer("nb".into(), Some(tx)));
    assert_eq!(rx.try_recv(), Ok(true), "delete-buffer -b answers found");
    assert_eq!(bufs.get("nb"), None);
}

#[test]
fn the_top_buffer_is_deleted_and_files_load_and_save() {
    let _lock = crate::util::lock_test_env();
    let _back = EnvBack(std::env::var("PSMUX_TARGET_SESSION").ok());
    let ns = Some("tdrops".to_string());
    let mut ids = ServerIds::new();
    let mut bufs = ServerBuffers::new();
    let mut a = session("A");
    let dir = std::env::temp_dir().join(format!("psmux_tdrops_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("in.txt");
    std::fs::write(&file, "FROM_FILE").unwrap();

    send_b(&mut a, &mut ids, &mut bufs, &ns, CtrlReq::LoadBuffer(file.display().to_string()));
    assert_eq!(bufs.top(), Some("FROM_FILE"), "BUG: load-buffer dropped");
    let out = dir.join("out.txt");
    send_b(&mut a, &mut ids, &mut bufs, &ns, CtrlReq::SaveBuffer(out.display().to_string()));
    assert_eq!(std::fs::read_to_string(&out).ok().as_deref(), Some("FROM_FILE"), "BUG: save-buffer dropped");
    send_b(&mut a, &mut ids, &mut bufs, &ns, CtrlReq::DeleteBuffer);
    assert_eq!(bufs.top(), None, "BUG: delete-buffer dropped");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_request_still_not_run_says_so_on_its_session_only() {
    let _lock = crate::util::lock_test_env();
    let _back = EnvBack(std::env::var("PSMUX_TARGET_SESSION").ok());
    let ns = Some("tdrops".to_string());
    let mut ids = ServerIds::new();
    let mut a = session("A");
    let mut b = session("B");
    let (tx, _rx) = std::sync::mpsc::channel();
    send(&mut a, &mut ids, &ns, CtrlReq::ShowWindowOptions(tx));
    assert_eq!(status(&a.app).as_deref(), Some("not supported in shared server mode yet: show-window-options"),
        "BUG: a refused request vanished without a word");
    assert_eq!(status(&b.app), None, "B is not told");
}

// r28 CtrlReq audit: lock-client, suspend-client and the prompt history
// commands run as in the default mode (arms copied from run_server); a
// binding or the prompt said "not supported in shared server mode yet".
#[test]
fn lock_suspend_and_prompt_history_are_served_as_in_the_default_mode() {
    let _lock = crate::util::lock_test_env();
    let _back = EnvBack(std::env::var("PSMUX_TARGET_SESSION").ok());
    let ns = Some("tdrops".to_string());
    let mut ids = ServerIds::new();
    let mut a = session("A");
    send(&mut a, &mut ids, &ns, CtrlReq::LockClient);
    assert_eq!(status(&a.app).as_deref(), Some("lock: not available on Windows"));
    send(&mut a, &mut ids, &ns, CtrlReq::SuspendClient);
    assert_eq!(status(&a.app).as_deref(), Some("suspend: not available on Windows"));
    a.app.command_history = vec!["set @one 1".to_string()];
    send(&mut a, &mut ids, &ns, CtrlReq::ShowPromptHistory(true));
    match &a.app.mode {
        crate::types::Mode::PopupMode { command, output, .. } => {
            assert_eq!(command, "show-prompt-history");
            assert_eq!(output, "0: set @one 1");
        }
        _ => panic!("BUG: show-prompt-history opened no popup"),
    }
    send(&mut a, &mut ids, &ns, CtrlReq::ClearPromptHistory);
    assert!(a.app.command_history.is_empty(), "BUG: clear-prompt-history left the history");
}

// #798 round 22: rename-session is served (it was the refused example here).
#[test]
fn rename_session_is_served_and_the_loop_follows_it() {
    let _lock = crate::util::lock_test_env();
    let _back = EnvBack(std::env::var("PSMUX_TARGET_SESSION").ok());
    let ns = Some("tdrops".to_string());
    let mut ids = ServerIds::new();
    let mut a = session("A");
    send(&mut a, &mut ids, &ns, CtrlReq::RenameSession("C".into()));
    assert_eq!(a.app.session_name, "C", "BUG: rename-session still refused");
    assert_eq!(status(&a.app), None, "no refusal on the status line");
    assert!(!a.lp.renamed, "run_request took the rename over (guard and peer entry)");
    // A move naming no other session is served too: -r with nothing to renumber.
    let (tx, rx) = mpsc::channel();
    send(&mut a, &mut ids, &ns, CtrlReq::MoveWindow {
        src: None, dst: None, detach: false, kill: false, renumber: true, after: false, before: false, resp: tx,
    });
    assert!(rx.try_recv().is_ok(), "BUG: move-window got no answer");
    assert_eq!(status(&a.app), None);
}

#[test]
fn internal_requests_stay_silent() {
    let _lock = crate::util::lock_test_env();
    let _back = EnvBack(std::env::var("PSMUX_TARGET_SESSION").ok());
    let ns = Some("tdrops".to_string());
    let mut ids = ServerIds::new();
    let mut a = session("A");
    send(&mut a, &mut ids, &ns, CtrlReq::DebugStall(0));
    assert_eq!(status(&a.app), None, "a request the user did not make shows nothing");
}

// r28 (#1014 case 3): the handler's forward of an attached client's
// `set -t B:` is answered as run_server answers it. Silent before, the
// handler ran the line in A. A target naming no session is tmux's error, on
// the status line and in the reply; one naming this session runs here.
#[test]
fn a_forward_request_of_the_handler_is_answered() {
    let _lock = crate::util::lock_test_env();
    let _back = EnvBack(std::env::var("PSMUX_TARGET_SESSION").ok());
    let ns = Some("tdrops".to_string());
    let mut ids = ServerIds::new();
    let mut a = session("A");
    let (reply_sender, reply_receiver) = mpsc::channel();
    let request = CtrlReq::ForwardToOtherSession("set -t B: -- @probe v".to_string(), reply_sender);
    send(&mut a, &mut ids, &ns, request);
    assert_eq!(reply_receiver.recv(), Ok(Err("can't find session: B".to_string())));
    assert_eq!(status(&a.app).as_deref(), Some("can't find session: B"));
    let (reply_sender, reply_receiver) = mpsc::channel();
    let request = CtrlReq::ForwardToOtherSession("set -t A: -- @probe v".to_string(), reply_sender);
    send(&mut a, &mut ids, &ns, request);
    assert_eq!(reply_receiver.recv(), Ok(Ok(false)), "its own session's set runs in the handler");
}

#[test]
fn the_ported_commands_run_as_one_shot_commands_too() {
    for ok in ["select-layout", "selectl", "next-layout", "nextl", "previous-layout", "prevl",
        "rotate-window", "rotatew", "swap-pane", "swapp", "respawn-pane", "respawnp",
        "clear-history", "clearhist", "set-buffer", "setb", "paste-buffer", "pasteb",
        "list-buffers", "lsb", "delete-buffer", "deleteb", "save-buffer", "saveb",
        "load-buffer", "loadb", "show-messages", "showmsgs"] {
        assert!(router::is_supported(ok), "{ok}");
    }
    for no in ["lock-server", "suspend-client", "lock-client"] {
        assert!(!router::is_supported(no), "{no}");
    }
}

#[test]
fn the_window_and_client_batch_runs_as_one_shot_commands() {
    // #798 step 3 item 3, second batch: refused by the router on master.
    for ok in ["respawn-window", "respawnw", "resize-window", "resizew", "find-window", "findw",
        "list-clients", "lsc", "refresh-client", "refresh", "show-window-options", "showw",
        // round 26: detach-client is served (-s routed, -a and -t across sessions)
        "detach-client", "detach"] {
        assert!(router::is_supported(ok), "BUG: {ok} is still refused");
    }
    // still refused: they need the server wide view or a design decision
    for no in ["lock-client", "suspend-client", "lock-server"] {
        assert!(!router::is_supported(no), "{no}");
    }
}

#[test]
fn find_window_lists_only_the_matching_windows_of_its_own_session() {
    let _lock = crate::util::lock_test_env();
    let _back = EnvBack(std::env::var("PSMUX_TARGET_SESSION").ok());
    let ns = Some("tdrops".to_string());
    let mut ids = ServerIds::new();
    let mut a = session("A");
    let mut b = session("B");
    let (tx, rx) = mpsc::channel();
    send(&mut a, &mut ids, &ns, CtrlReq::FindWindow(tx, crate::find_window::FindWindow::parse(&["zz"]).unwrap()));
    assert_eq!(rx.try_recv().as_deref(), Ok(""),
        "BUG: find-window got no reply (the request was refused)");
    assert_eq!(status(&a.app), None, "a supported request shows no refusal");
    let (tx, rx) = mpsc::channel();
    send(&mut b, &mut ids, &ns, CtrlReq::FindWindow(tx, crate::find_window::FindWindow::parse(&[""]).unwrap()));
    assert!(rx.try_recv().is_ok(), "BUG: find-window got no reply from B");
}

#[test]
fn list_clients_answers_with_the_clients_of_its_own_session() {
    let _lock = crate::util::lock_test_env();
    let _back = EnvBack(std::env::var("PSMUX_TARGET_SESSION").ok());
    let ns = Some("tdrops".to_string());
    let mut ids = ServerIds::new();
    let mut a = session("A");
    // A session with no attached client lists nothing, as in tmux (#434).
    let (tx, rx) = mpsc::channel();
    send(&mut a, &mut ids, &ns, CtrlReq::ListClients(tx));
    assert_eq!(rx.try_recv().as_deref(), Ok(""),
        "BUG: list-clients got no reply (the request was refused)");
    let (tx, rx) = mpsc::channel();
    send(&mut a, &mut ids, &ns, CtrlReq::ListClientsFormat(tx, "#{client_session}".into(), None));
    assert_eq!(rx.try_recv().as_deref(), Ok(""), "BUG: list-clients -F got no reply");
    assert_eq!(status(&a.app), None);
}

#[test]
fn refresh_client_redraws_without_a_refusal() {
    let _lock = crate::util::lock_test_env();
    let _back = EnvBack(std::env::var("PSMUX_TARGET_SESSION").ok());
    let ns = Some("tdrops".to_string());
    let mut ids = ServerIds::new();
    let mut a = session("A");
    send(&mut a, &mut ids, &ns, CtrlReq::RefreshClient);
    assert_eq!(status(&a.app), None,
        "BUG: refresh-client from a binding said it is not supported");
}

#[test]
fn server_info_and_info_reach_show_messages_through_the_default_aliases() {
    let a = session("A");
    let alias = |name: &str| alias_of(&a.app.command_aliases, name);
    assert_eq!(alias("server-info").as_deref(), Some("show-messages -JT"));
    assert_eq!(alias("info").as_deref(), Some("show-messages -JT"));
    for line in [
        "server-info",
        "info",
        "show-messages -JT",
        "show-messages -t /dev/pts/0",
        "showmsgs",
    ] {
        assert_eq!(
            router::first_unsupported_aliased(line, alias),
            None,
            "{line}"
        );
    }
}

#[test]
fn show_messages_answers_with_the_summary_of_its_own_session() {
    let _lock = crate::util::lock_test_env();
    let _back = EnvBack(std::env::var("PSMUX_TARGET_SESSION").ok());
    let ns = Some("tdrops".to_string());
    let mut ids = ServerIds::new();
    let mut a = session("A");
    let mut b = session("B");
    let (tx, rx) = mpsc::channel();
    send(&mut a, &mut ids, &ns, CtrlReq::ServerInfo(tx));
    let from_a = rx
        .try_recv()
        .expect("BUG: show-messages got no reply from A");
    let (tx, rx) = mpsc::channel();
    send(&mut b, &mut ids, &ns, CtrlReq::ServerInfo(tx));
    let from_b = rx
        .try_recv()
        .expect("BUG: show-messages got no reply from B");
    let lines_a: Vec<&str> = from_a.lines().collect();
    let lines_b: Vec<&str> = from_b.lines().collect();
    assert_eq!(lines_a.len(), 6, "{from_a}");
    assert_eq!(lines_b.len(), 6, "{from_b}");
    assert_eq!(lines_a[2], "session: A", "{from_a}");
    assert_eq!(lines_b[2], "session: B", "{from_b}");
    assert!(lines_a[5].ends_with("\\tdrops__A.port"), "{from_a}");
    assert!(lines_b[5].ends_with("\\tdrops__B.port"), "{from_b}");
    assert_eq!(
        lines_a[1], lines_b[1],
        "one shared server answers for both sessions"
    );
}

// r27-shC: run-command (psmux's own, the line a binding or the prompt runs)
// was refused, so `run-command new-session -d -s x` made nothing in shared
// mode (test_issue200_new_session B5, test_issue200_proof [3]) and its reply
// channel closed without an answer.
#[test]
fn run_command_runs_its_line_and_answers() {
    let _lock = crate::util::lock_test_env();
    let _back = EnvBack(std::env::var("PSMUX_TARGET_SESSION").ok());
    let ns = Some("tdrops".to_string());
    let mut ids = ServerIds::new();
    let mut a = session("A");
    assert!(router::is_supported("run-command") && router::is_supported("runcmd"),
        "BUG: run-command is refused by the router");
    let (tx, rx) = mpsc::channel();
    send(&mut a, &mut ids, &ns, CtrlReq::RunCommand("set -g @rc yes".into(), tx));
    assert_eq!(rx.try_recv().as_deref(), Ok("OK"), "BUG: run-command got no answer");
    assert_eq!(a.app.global_session_user_options.get("@rc").map(String::as_str), Some("yes"),
        "BUG: run-command did not run its line");
    assert_eq!(status(&a.app), None, "a served run-command shows no refusal");
    // A command the shared server refuses stays refused inside it.
    let (tx, rx) = mpsc::channel();
    send(&mut a, &mut ids, &ns, CtrlReq::RunCommand("lock-server".into(), tx));
    let reply = rx.try_recv().expect("an answer");
    assert!(reply.starts_with("error:") && reply.contains("lock-server"), "{reply}");
}
