// #798 round 22: run-shell, if-shell (on a listener), wait-for, pipe-pane,
// display-menu, display-popup, choose-buffer and customize-mode on the shared
// server. Pure checks: no server, no sockets.

use super::router;
use super::wait_for;
use crate::types::WaitForOp;
use std::collections::HashMap;

#[test]
fn the_round_22_commands_and_their_aliases_are_served() {
    for name in [
        "run-shell", "run", "if-shell", "if", "wait-for", "wait", "pipe-pane", "pipep",
        "display-menu", "menu", "display-popup", "popup", "choose-buffer", "chooseb", "customize-mode",
    ] {
        assert!(router::is_supported(name), "{name}");
        assert_eq!(router::first_unsupported(name), None, "{name}");
    }
    assert_eq!(router::first_unsupported("run-shell 'echo #{session_name}'"), None);
    assert_eq!(router::first_unsupported("wait-for -S ch ; wait-for -L ch"), None);
    assert_eq!(router::first_unsupported("pipe-pane -o 'cat > x.log'"), None);
    assert_eq!(router::first_unsupported("display-menu -T t a a 'set -g @m 1'"), None);
}

#[test]
fn an_if_shell_line_is_refused_when_a_branch_is() {
    // The reason if-shell was refused: the protocol handler runs the chosen
    // branch in place, past the router. Now the router reads the branches.
    assert_eq!(router::first_unsupported("if-shell 'exit 0' 'set -g @a 1'"), None);
    assert_eq!(router::first_unsupported("if-shell 'exit 0' 'set -g @a 1' 'set -g @b 1'"), None);
    assert_eq!(
        router::first_unsupported("if-shell 'exit 0' 'lock-client -t c'"),
        Some("lock-client".into()),
        "the true branch"
    );
    assert_eq!(
        router::first_unsupported("if 'exit 1' 'neww' 'suspend-client'"),
        Some("suspend-client".into()),
        "the false branch, by the alias"
    );
    // a list inside a branch, and a branch's own if-shell
    assert_eq!(
        router::first_unsupported("if-shell true 'neww ; lock-client -t c'"),
        Some("lock-client".into())
    );
    assert_eq!(
        router::first_unsupported("if-shell true \"if-shell -F 1 'suspend-client'\""),
        Some("suspend-client".into())
    );
    // flags, -t and its value are not the condition or a branch
    assert_eq!(router::first_unsupported("if-shell -b -t =A 'exit 0' 'neww'"), None);
    assert_eq!(
        router::first_unsupported("if-shell -F -t =A 1 'suspend-client'"),
        Some("suspend-client".into())
    );
    // the condition is a shell command, never a psmux command line
    assert_eq!(router::first_unsupported("if-shell 'link-window' 'neww'"), None);
    // later in a list
    assert_eq!(
        router::first_unsupported("neww ; if-shell true 'suspend-client'"),
        Some("suspend-client".into())
    );
}

#[test]
fn if_shell_branches_reads_brace_blocks_and_flags() {
    let words = |s: &str| crate::commands::parse_command_line(s);
    let args = words("if-shell -F 1 { set -g @a 1 } { set -g @b 2 }");
    assert_eq!(
        router::if_shell_branches(&args[1..]),
        vec!["set -g @a 1".to_string(), "set -g @b 2".to_string()]
    );
    let args = words("if-shell -bt =A 'true' 'neww -d'");
    assert_eq!(router::if_shell_branches(&args[1..]), vec!["neww -d".to_string()]);
    let args = words("if-shell 'true'");
    assert!(router::if_shell_branches(&args[1..]).is_empty());
}

#[test]
fn a_branch_carried_in_by_an_alias_is_checked() {
    let mut map = HashMap::new();
    map.insert("sneak".to_string(), "if-shell true 'suspend-client'".to_string());
    map.insert("fine".to_string(), "if-shell true 'neww -d'".to_string());
    let lookup = |n: &str| map.get(n).cloned();
    assert_eq!(router::first_unsupported_aliased("sneak", lookup), Some("suspend-client".into()));
    assert_eq!(router::first_unsupported_aliased("fine", lookup), None);
    // and inside a branch, an alias of a refused command
    map.insert("lw".to_string(), "lock-client -t c".to_string());
    let lookup = |n: &str| map.get(n).cloned();
    assert_eq!(router::first_unsupported_aliased("if-shell true lw", lookup), Some("lock-client".into()));
}

#[test]
fn wait_for_has_one_table_for_the_server() {
    // Two sessions' requests land in the same table: a lock taken through one
    // is the lock the other one sees, and its -L queues behind it.
    use crate::server::wait_for::{WaitState, Waiter};
    let ch = format!("r22-{}", std::process::id());
    let first = Waiter::new();
    wait_for::apply(ch.clone(), WaitForOp::Lock, &first);
    assert_eq!(first.state(), WaitState::Done);
    assert!(wait_for::is_locked(&ch));
    let second = Waiter::new();
    wait_for::apply(ch.clone(), WaitForOp::Lock, &second);
    assert_eq!(second.state(), WaitState::Queued, "the other session's -L waits");
    wait_for::apply(ch.clone(), WaitForOp::Unlock, &Waiter::new());
    assert_eq!(second.state(), WaitState::Done, "-U hands the lock over");
    assert!(wait_for::is_locked(&ch));
    wait_for::apply(ch.clone(), WaitForOp::Unlock, &Waiter::new());
    assert!(!wait_for::is_locked(&ch));
}

#[test]
fn customize_writes_are_global_set_lines() {
    let app = crate::types::AppState::new("t".to_string());
    assert_eq!(super::customize_write(&app, "status-left", Some("[#S] x")), "set -g status-left \"[#S] x\"");
    assert_eq!(super::customize_write(&app, "escape-time", Some("20")), "set -s escape-time 20");
    assert_eq!(super::customize_write(&app, "mode-keys", None), "set -gu mode-keys");
    assert_eq!(super::customize_write(&app, "escape-time", None), "set -su escape-time");
    // and the router propagates them as server wide writes
    assert!(router::is_global_write(&super::customize_write(&app, "status-left", Some("x"))));
    assert!(router::is_global_write(&super::customize_write(&app, "escape-time", None)));
}
