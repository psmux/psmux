// #798 step 3 (#897 D): what the shared server's held EMPTY server answers
// (src/server/shared/router.rs `HELD_SERVES`). Pure: no server.
//
// tmux 3.4, measured in WSL (`tmux -L x start-server \; set -g exit-empty
// off`, then each command with no session): display-message, show-options,
// set-option, list-keys, list-sessions and new-session work; new-window,
// split-window, list-windows, send-keys, kill-session, has-session,
// select-window, rename-session, capture-pane and list-panes fail with
// `no current target`.

use crate::server::shared::router;

#[test]
fn held_server_serves_what_tmux_runs_with_no_session() {
    for line in [
        "display-message -p '#{pid}'",
        "display -p x",
        "show-options -g exit-empty",
        "show -gv @x",
        "set-option -g exit-empty off",
        "set -g @x 1",
        "setw -g mode-keys vi",
        "setenv -g FOO bar",
        "showenv -g",
        "set-hook -g session-created 'display x'",
        "bind-key -n F5 display x",
        "unbind F5",
        "list-keys",
        "lsk",
        "list-commands",
        "ls",
        "list-clients",
        "kill-server",
        "new-session -d -s z",
        "new -d",
        "source-file f.conf",
        "if-shell true 'set -g @a 1' 'set -g @a 2'",
        "run-shell 'echo x'",
        "wait-for -S ch",
        "set-buffer x",
        "list-buffers",
        "show-messages",
        "__config-warnings",
        // the CLI's set-option barrier line
        "session-info",
    ] {
        assert_eq!(router::first_needing_session_aliased(line, |_| None), None, "{line}");
    }
}

#[test]
fn held_server_refuses_what_needs_a_session() {
    for (line, name) in [
        ("new-window", "new-window"),
        ("neww -d", "neww"),
        ("split-window -h", "split-window"),
        ("list-windows", "list-windows"),
        ("send-keys x", "send-keys"),
        ("kill-session", "kill-session"),
        ("has-session", "has-session"),
        ("select-window -t 0", "select-window"),
        ("rename-session x", "rename-session"),
        ("capture-pane -p", "capture-pane"),
        ("list-panes", "list-panes"),
        ("switch-client -t x", "switch-client"),
        ("run-command 'new-window'", "run-command"),
        // anywhere in a list, and in an if-shell branch
        ("set -g @a 1 ; new-window", "new-window"),
        ("if-shell true new-window", "new-window"),
        ("if-shell false 'display x' 'split-window'", "split-window"),
    ] {
        assert_eq!(router::first_needing_session_aliased(line, |_| None).as_deref(), Some(name), "{line}");
    }
}

#[test]
fn held_server_applies_command_aliases_first() {
    // An alias cannot carry a window command in under a served name.
    let alias = |n: &str| (n == "lk").then(|| "list-keys ; new-window".to_string());
    assert_eq!(router::first_needing_session_aliased("lk", alias).as_deref(), Some("new-window"));
    let alias = |n: &str| (n == "q").then(|| "display -p x".to_string());
    assert_eq!(router::first_needing_session_aliased("q", alias), None);
}

#[test]
fn every_held_command_is_also_served_by_the_shared_server() {
    // The held list only narrows what the shared server runs.
    for name in router::HELD_SERVES {
        assert!(router::is_supported(name), "{name}");
    }
}

#[test]
fn server_wide_listings_are_served_and_session_ones_are_not() {
    // tmux 3.4 on an empty server: `list-windows -a` and `list-panes -a`
    // print nothing at exit 0; without -a they need a session.
    for line in ["list-windows -a", "lsw -a", "list-windows -aF '#{window_id}'", "list-panes -a", "lsp -a -F x"] {
        assert_eq!(router::first_needing_session_aliased(line, |_| None), None, "{line}");
    }
    for line in ["list-windows", "list-windows -F '#{window_id}'", "list-panes -t x", "list-windows -F -a"] {
        assert!(router::first_needing_session_aliased(line, |_| None).is_some(), "{line}");
    }
}
