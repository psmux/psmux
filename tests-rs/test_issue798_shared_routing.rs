// #798 step 3 item 1: which session of a shared server a command line, or a
// switch-client target, belongs to (src/server/shared/route.rs). Pure: no
// server is started.

use super::*;

fn refs() -> Vec<SessionRef<'static>> {
    vec![
        SessionRef { sid: 1, name: "A", base: "ns__A" },
        SessionRef { sid: 2, name: "B", base: "ns__B" },
        SessionRef { sid: 3, name: "build", base: "ns__build" },
        SessionRef { sid: 4, name: "bugs", base: "ns__bugs" },
    ]
}

#[test]
fn find_session_follows_tmux_order() {
    let r = refs();
    assert_eq!(find_session("B", &r), Some(2));
    assert_eq!(find_session("=B", &r), Some(2));
    assert_eq!(find_session("$3", &r), Some(3));
    assert_eq!(find_session("ns__bugs", &r), Some(4));
    // a unique prefix, and an ambiguous one
    assert_eq!(find_session("bui", &r), Some(3));
    assert_eq!(find_session("bu", &r), None);
    // `=` is exact only
    assert_eq!(find_session("=bui", &r), None);
    assert_eq!(find_session("nope", &r), None);
    assert_eq!(find_session("$99", &r), None);
    assert_eq!(find_session("", &r), None);
}

#[test]
fn explicit_session_targets_route_to_the_sibling() {
    let r = refs();
    assert_eq!(sibling_for_line("new-window -d -t B: -n x", 1, &r), Some(2));
    assert_eq!(sibling_for_line("rename-window -t B:0 x", 1, &r), Some(2));
    assert_eq!(sibling_for_line("send-keys -t =B:1.2 ls Enter", 1, &r), Some(2));
    assert_eq!(sibling_for_line("set -t B: @x 1", 1, &r), Some(2));
    assert_eq!(sibling_for_line("display -p -t$2: x", 1, &r), Some(2));
    assert_eq!(sibling_for_line("split-window -t '$3:1'", 1, &r), Some(3));
}

#[test]
fn own_session_and_unknown_sessions_stay() {
    let r = refs();
    assert_eq!(sibling_for_line("new-window -t A:", 1, &r), None);
    assert_eq!(sibling_for_line("new-window -t nope:", 1, &r), None);
    assert_eq!(sibling_for_line("new-window -t bu:", 1, &r), None);
    // no target, or one that names no session
    assert_eq!(sibling_for_line("new-window -d", 1, &r), None);
    assert_eq!(sibling_for_line("select-window -t :1", 1, &r), None);
    assert_eq!(sibling_for_line("select-pane -t %5", 1, &r), None);
    assert_eq!(sibling_for_line("select-window -t @5", 1, &r), None);
}

#[test]
fn a_bare_word_routes_only_for_session_target_commands() {
    let r = refs();
    assert_eq!(sibling_for_line("kill-session -t B", 1, &r), Some(2));
    assert_eq!(sibling_for_line("has-session -t B", 1, &r), Some(2));
    assert_eq!(sibling_for_line("list-windows -t B", 1, &r), Some(2));
    assert_eq!(sibling_for_line("setenv -t B FOO bar", 1, &r), Some(2));
    // a window target: B may be a window of the current session
    assert_eq!(sibling_for_line("select-window -t B", 1, &r), None);
    assert_eq!(sibling_for_line("new-window -t B", 1, &r), None);
}

#[test]
fn commands_whose_target_is_not_in_their_session_never_route() {
    let r = refs();
    for line in [
        "switch-client -t B:1",
        "detach-client -t B:1",
        "new-session -d -t B:",
        "move-window -s A:1 -t B:",
        "swap-pane -s A:1 -t B:0",
        "swap-window -s A:1 -t B:0",
        "link-window -s A:1 -t B:",
        "set-buffer -t B: x",
    ] {
        assert_eq!(sibling_for_line(line, 1, &r), None, "{line}");
    }
}

#[test]
fn detach_client_s_runs_in_the_session_it_names() {
    // #798 round 26: -s is a session (CMD_FIND_SESSION); -t is a client.
    let r = refs();
    assert_eq!(sibling_for_line("detach-client -s B", 1, &r), Some(2));
    assert_eq!(sibling_for_line("detach -P -s =B", 1, &r), Some(2));
    assert_eq!(sibling_for_line("detach-client -sB", 1, &r), Some(2));
    assert_eq!(sibling_for_line("detach-client -s B:", 1, &r), Some(2));
    assert_eq!(sibling_for_line("detach-client -s A", 1, &r), None);
    assert_eq!(sibling_for_line("detach-client -a -t /dev/pts/3", 1, &r), None);
    assert_eq!(sibling_for_line("detach-client -t B", 1, &r), None);
}

#[test]
fn join_pane_move_pane_and_break_pane_run_where_their_target_is() {
    // #798 round 23: their handler resolves -t in its own session and drops
    // a session part, so the line runs in the session -t names; a -s in
    // another session is then moved by the loop (server::across).
    let r = refs();
    for line in [
        "join-pane -s A:1 -t B:0",
        "joinp -s A:1 -t =B:0",
        "move-pane -s A:1.1 -t B:0",
        "break-pane -s A:0.1 -t B:",
        "breakp -t B:3",
    ] {
        assert_eq!(sibling_for_line(line, 1, &r), Some(2), "{line}");
    }
    assert_eq!(sibling_for_line("join-pane -s B:1 -t A:0", 1, &r), None);
    assert_eq!(sibling_for_line("break-pane -s B:0.1 -t :4", 1, &r), None);
}

#[test]
fn lists_and_clusters_are_left_alone() {
    let r = refs();
    assert_eq!(sibling_for_line("new-window -t B: ; new-window -t A:", 1, &r), None);
    assert_eq!(sibling_for_line("new-window -dt B:", 1, &r), Some(2));
    assert_eq!(sibling_for_line("new-window -- -t B:", 1, &r), None);
}

#[test]
fn the_target_is_read_where_the_sessions_handler_reads_it() {
    let r = refs();
    for line in [
        "bind -n F7 send-keys -t B: -l XQ",
        "bind-key -T root F7 new-window -t B:",
        "set-hook -g after-split-window new-window -t B:",
        "confirm-before -p x kill-session -t B:",
        "kill-session -at B",
        "send-keys -lt B: x",
        "new-window -- -t B:",
        "send-keys -t A: -tB: x",
        "send-keys -t A: x -tB: -t",
    ] {
        assert_eq!(sibling_for_line(line, 1, &r), None, "{line}");
    }
    for line in [
        "new-window -dt B:",
        "kill-pane -at B:1",
        "set @x v -t B:",
        "set -t B: @x 1",
        "new-window x -t B:",
        "display -p -t$2: x",
        "new-window -dt A: -t B:",
        "new-window -t A: -t B:",
        "send-keys -tA: -t B: x",
        "send-keys -t A: -t=B: x",
    ] {
        assert_eq!(sibling_for_line(line, 1, &r), Some(2), "{line}");
    }
}

#[test]
fn switch_client_destination_needs_a_window_or_pane_of_a_sibling() {
    let r = refs();
    let none = |_: usize, _: IdKind, _: usize| false;
    assert_eq!(switch_client_destination("B:1", 1, &r, none), Some(2));
    assert_eq!(switch_client_destination("B:SW.1", 1, &r, none), Some(2));
    assert_eq!(switch_client_destination("=B:1", 1, &r, none), Some(2));
    // a session alone is the session's own handler's switch
    assert_eq!(switch_client_destination("B", 1, &r, none), None);
    assert_eq!(switch_client_destination("B:", 1, &r, none), None);
    // the own session selects in place
    assert_eq!(switch_client_destination("A:1", 1, &r, none), None);
    assert_eq!(switch_client_destination("nope:1", 1, &r, none), None);
}

#[test]
fn switch_client_destination_finds_the_owner_of_a_server_wide_id() {
    let r = refs();
    // pane %7 and window @3 are in B; pane %1 is in A
    let holds = |sid: usize, kind: IdKind, id: usize| match (sid, kind, id) {
        (2, IdKind::Pane, 7) | (2, IdKind::Window, 3) | (1, IdKind::Pane, 1) => true,
        _ => false,
    };
    assert_eq!(switch_client_destination("%7", 1, &r, holds), Some(2));
    assert_eq!(switch_client_destination("@3", 1, &r, holds), Some(2));
    assert_eq!(switch_client_destination("%1", 1, &r, holds), None);
    assert_eq!(switch_client_destination("%99", 1, &r, holds), None);
}

#[test]
fn within_session_drops_the_session_part() {
    assert_eq!(within_session("B:1.2"), ":1.2");
    assert_eq!(within_session("=B:SW"), ":SW");
    assert_eq!(within_session("%7"), "%7");
    assert_eq!(within_session("@3"), "@3");
}

#[test]
fn a_one_shot_copy_mode_is_served() {
    // the dispatcher has copy mode's arms; the router refused the command
    assert!(crate::server::shared::router::is_supported("copy-mode"));
    assert_eq!(crate::server::shared::router::first_unsupported("copy-mode -t =a:"), None);
}

#[test]
fn server_start_args_of_a_binding_new_session() {
    let a: Vec<String> = ["psmux", "server", "-s", "N1", "-L", "ns", "-d", "C:\\w", "-n", "win", "-x", "100", "-y", "40", "-e", "K=V", "-c", "cmd /k echo"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let (ns, req) = crate::server::shared::cli::server_start_args(&a).expect("parsed");
    assert_eq!(ns.as_deref(), Some("ns"));
    assert_eq!(req.name.as_deref(), Some("N1"));
    assert_eq!(req.start_dir.as_deref(), Some("C:\\w"));
    assert_eq!(req.window_name.as_deref(), Some("win"));
    assert_eq!((req.width, req.height), (Some(100), Some(40)));
    assert_eq!(req.env, vec![("K".to_string(), "V".to_string())]);
    assert_eq!(req.command.as_deref(), Some("cmd /k echo"));
    // the shared server itself, and a server without a session name
    let shared: Vec<String> = ["psmux", "server", "--shared-server"].iter().map(|s| s.to_string()).collect();
    assert!(crate::server::shared::cli::server_start_args(&shared).is_none());
    let other: Vec<String> = ["psmux", "new-session", "-s", "x"].iter().map(|s| s.to_string()).collect();
    assert!(crate::server::shared::cli::server_start_args(&other).is_none());
}

/// check_server_start with the switch at per-session runs master's path:
/// Ok, and nothing of the shared server (no expected forward) is touched. With
/// the switch at shared outside a shared server it is refused, as in step 1.
#[test]
fn check_server_start_per_session_arm_is_masters() {
    let _lock = crate::util::lock_test_env();
    let saved = std::env::var("PSMUX_SERVER_MODE").ok();
    assert!(!crate::server::shared::server::in_shared_server(), "a test process is no shared server");
    let before = crate::server::shared::server::pending_forwards();

    std::env::set_var("PSMUX_SERVER_MODE", "per-session");
    assert_eq!(crate::server::shared::check_server_start(), Ok(()));
    assert_eq!(crate::server::shared::server::pending_forwards(), before, "per session expects no forward");

    std::env::set_var("PSMUX_SERVER_MODE", "shared");
    let r = crate::server::shared::check_server_start();
    assert_eq!(r, Err(crate::server::shared::not_available_message()));
    assert_eq!(crate::server::shared::server::pending_forwards(), before, "outside the shared server no forward either");

    match saved {
        Some(v) => std::env::set_var("PSMUX_SERVER_MODE", v),
        None => std::env::remove_var("PSMUX_SERVER_MODE"),
    }
}

#[test]
fn queue_loop_start_outside_the_shared_server_queues_nothing() {
    let _lock = crate::util::lock_test_env();
    let saved = std::env::var("PSMUX_SERVER_MODE").ok();
    assert!(
        !crate::server::shared::server::in_shared_server(),
        "a test process is no shared server"
    );

    for mode in ["per-session", "shared"] {
        std::env::set_var("PSMUX_SERVER_MODE", mode);
        let env = vec![("K".to_string(), "V".to_string())];
        let queued = crate::server::shared::queue_loop_start(
            Some("X"),
            None,
            Some("sub"),
            None,
            &env,
            (80, 24),
            7,
        );
        assert!(!queued, "mode {mode}: the caller goes on to master's path");
        assert_eq!(
            crate::server::shared::server::queued_starts(),
            0,
            "mode {mode}: nothing is queued"
        );
    }

    match saved {
        Some(v) => std::env::set_var("PSMUX_SERVER_MODE", v),
        None => std::env::remove_var("PSMUX_SERVER_MODE"),
    }
}

#[test]
fn prepare_hook_start_needs_a_usable_hook_session_directory() {
    use crate::server::shared::router::NewSessionArgs;
    use crate::server::shared::server::prepare_hook_start;
    let dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    assert!(dir.is_absolute() && dir.is_dir());
    let missing = dir.join("psmux-798-no-such-directory");
    let relative = std::path::PathBuf::from("relative-directory");
    let with_dir = |start_dir: Option<&str>| NewSessionArgs {
        start_dir: start_dir.map(str::to_string),
        ..Default::default()
    };

    for bad in [None, Some(relative.as_path()), Some(missing.as_path())] {
        for start_dir in [None, Some("sub")] {
            let mut args = with_dir(start_dir);
            assert!(
                prepare_hook_start(&mut args, bad).is_err(),
                "{bad:?} with -c {start_dir:?}"
            );
            assert_eq!(
                args,
                with_dir(start_dir),
                "{bad:?} with -c {start_dir:?} leaves the arguments"
            );
        }
    }

    let mut args = with_dir(None);
    assert_eq!(prepare_hook_start(&mut args, Some(&dir)), Ok(()));
    assert_eq!(args.start_dir, None);
    assert_eq!(args.cwd.as_deref(), Some(dir.to_string_lossy().as_ref()));

    let mut args = with_dir(Some("sub"));
    assert_eq!(prepare_hook_start(&mut args, Some(&dir)), Ok(()));
    assert_eq!(
        args.start_dir.as_deref(),
        Some(dir.join("sub").to_string_lossy().as_ref())
    );
    assert_eq!(args.cwd.as_deref(), Some(dir.to_string_lossy().as_ref()));

    let absolute = missing.to_string_lossy().into_owned();
    for hook_dir in [None, Some(relative.as_path())] {
        let mut args = with_dir(Some(&absolute));
        assert_eq!(
            prepare_hook_start(&mut args, hook_dir),
            Ok(()),
            "an absolute -c needs no hook directory"
        );
        assert_eq!(args, with_dir(Some(&absolute)));
    }
}
