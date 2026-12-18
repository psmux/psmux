// #798: `new-session -t` from a binding, the prompt or a hook, and
// `kill-session -g`, in the shared server (src/server/shared/server.rs,
// groups.rs, mod.rs). The parts that are pure or process local; the end to end
// checks are tests/test_issue798_shared_group_inside.ps1.

use super::*;

fn w(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn kill_session_g_flag_is_read_as_tmux_getopt_reads_it() {
    use super::groups::kill_session_wants_group as g;
    assert!(g(&w(&["-g"])));
    assert!(g(&w(&["-g", "-t", "x"])));
    assert!(g(&w(&["-t", "x", "-g"])));
    assert!(g(&w(&["-gt", "x"])));
    assert!(g(&w(&["-gtx"])));
    // -t takes the next word, so this -g is its value
    assert!(!g(&w(&["-t", "-g"])));
    // the flag region ends at an operand or --
    assert!(!g(&w(&["x", "-g"])));
    assert!(!g(&w(&["--", "-g"])));
    // -a and -C win over -g (cmd-kill-session.c checks them first)
    assert!(!g(&w(&["-ag"])));
    assert!(!g(&w(&["-g", "-a"])));
    assert!(!g(&w(&["-C", "-g"])));
    assert!(!g(&w(&["-g", "-f", "x", "-a"])));
    assert!(!g(&w(&[])));
    assert!(!g(&w(&["-t", "x"])));
}

#[test]
fn kill_session_target_is_read_in_the_flag_region() {
    use super::groups::kill_session_target as t;
    assert_eq!(t(&w(&["-g", "-t", "A"])), Some("A".to_string()));
    assert_eq!(t(&w(&["-tA", "-g"])), Some("A".to_string()));
    assert_eq!(t(&w(&["-gt=A"])), Some("=A".to_string()));
    assert_eq!(t(&w(&["-g"])), None);
    assert_eq!(t(&w(&["-f", "-t"])), None);
}

#[test]
fn a_group_kill_mark_is_taken_once_and_only_for_its_session() {
    mark_group_kill("gk_one");
    assert!(!take_group_kill("gk_two"));
    assert!(take_group_kill("gk_one"));
    assert!(!take_group_kill("gk_one"), "a mark is used once");
}

#[test]
fn outside_the_shared_server_kill_session_g_marks_nothing() {
    assert!(!in_shared_server(), "a test process is no shared server");
    crate::server::shared::note_group_kill("gk_outside", &["-g"]);
    assert!(!take_group_kill("gk_outside"));
    crate::server::shared::note_group_kill_on_connection(&w(&["kill-session", "-g", "-t", "gk_conn"]));
    assert!(!take_group_kill("gk_conn"));
}

#[test]
fn the_cli_line_is_masters_without_g_and_under_the_default_mode() {
    let _lock = crate::util::lock_test_env();
    let saved = std::env::var("PSMUX_SERVER_MODE").ok();
    for mode in [None, Some("per-session"), Some("shared")] {
        match mode {
            Some(m) => std::env::set_var("PSMUX_SERVER_MODE", m),
            None => std::env::remove_var("PSMUX_SERVER_MODE"),
        }
        for args in [w(&[]), w(&["-t", "x"]), w(&["-a", "-t", "x"]), w(&["-ag"])] {
            assert_eq!(
                crate::server::shared::cli_kill_session_line(&args),
                "kill-session\n",
                "mode {mode:?} args {args:?}"
            );
        }
    }
    std::env::set_var("PSMUX_SERVER_MODE", "per-session");
    assert_eq!(crate::server::shared::cli_kill_session_line(&w(&["-g", "-t", "x"])), "kill-session\n");
    std::env::set_var("PSMUX_SERVER_MODE", "shared");
    assert_eq!(crate::server::shared::cli_kill_session_line(&w(&["-g", "-t", "x"])), "kill-session -g\n");
    match saved {
        Some(v) => std::env::set_var("PSMUX_SERVER_MODE", v),
        None => std::env::remove_var("PSMUX_SERVER_MODE"),
    }
}

#[test]
fn outside_the_shared_server_new_session_t_goes_on_to_masters_arm() {
    let _lock = crate::util::lock_test_env();
    let saved = std::env::var("PSMUX_SERVER_MODE").ok();
    for mode in ["per-session", "shared"] {
        std::env::set_var("PSMUX_SERVER_MODE", mode);
        let mut app = AppState::new("grp_inside".to_string());
        let took = crate::server::shared::new_grouped_session_inside(
            &mut app,
            &["new-session", "-d", "-t", "A", "-s", "G"],
        );
        assert!(!took, "mode {mode}: the arm goes on as on master");
        assert!(app.status_message.is_none(), "mode {mode}: nothing said");
        assert_eq!(queued_starts(), 0, "mode {mode}: nothing queued");
    }
    match saved {
        Some(v) => std::env::set_var("PSMUX_SERVER_MODE", v),
        None => std::env::remove_var("PSMUX_SERVER_MODE"),
    }
}

#[test]
fn a_grouped_start_on_the_loop_queue_keeps_its_group() {
    queue_grouped_start(5, NewSessionArgs { name: Some("G".into()), ..Default::default() }, "A".into());
    queue_start(6, NewSessionArgs { name: Some("H".into()), ..Default::default() });
    let q = HOOK_STARTS.with(|q| std::mem::take(&mut *q.borrow_mut()));
    assert_eq!(q.len(), 2);
    assert_eq!((q[0].0, q[0].1.name.as_deref(), q[0].2.as_deref()), (5, Some("G"), Some("A")));
    assert_eq!((q[1].0, q[1].1.name.as_deref(), q[1].2.as_deref()), (6, Some("H"), None));
}

#[test]
fn a_connection_kill_session_g_marks_its_target_or_its_own_session() {
    note_group_kill_on_connection(&w(&["kill-session", "-g", "-t", "=gk_t:"]));
    assert!(take_group_kill("gk_t"), "the exact name, = and : stripped");
    CONNECTION_SESSION.with(|c| *c.borrow_mut() = Some("gk_own".to_string()));
    note_group_kill_on_connection(&w(&["kill-session", "-g"]));
    assert!(take_group_kill("gk_own"), "no -t: this connection's session");
    note_group_kill_on_connection(&w(&["kill-session", "-t", "gk_own"]));
    note_group_kill_on_connection(&w(&["kill-session", "-a", "-g"]));
    note_group_kill_on_connection(&w(&["kill-window", "-g"]));
    assert!(!take_group_kill("gk_own"), "no -g, -a, or another command: no mark");
    CONNECTION_SESSION.with(|c| *c.borrow_mut() = None);
}

#[test]
fn a_start_queued_by_a_hook_carries_no_hooks() {
    // tmux: a hook's new-session runs with CMDQ_STATE_NOHOOKS, so the session
    // it makes fires no session-created; a binding's or prompt's does.
    {
        let _scope = crate::commands::NoHooksScope::enter();
        queue_start(7, NewSessionArgs { name: Some("FH".into()), ..Default::default() });
        queue_grouped_start(7, NewSessionArgs { name: Some("FG".into()), ..Default::default() }, "A".into());
    }
    queue_start(8, NewSessionArgs { name: Some("FB".into()), ..Default::default() });
    let q = HOOK_STARTS.with(|q| std::mem::take(&mut *q.borrow_mut()));
    assert_eq!(q.len(), 3);
    assert!(q[0].3 && q[1].3, "queued inside a hook scope");
    assert!(!q[2].3, "queued outside any hook scope");
}
