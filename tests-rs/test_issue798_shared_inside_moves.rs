// #798 round 22: break-pane, join-pane, move-pane, move-window, swap-window
// and rename-session inside one session of the shared server
// (src/server/shared/moves.rs, router.rs, dispatch.rs). Pure: no server.

use super::*;
use crate::server::shared::router;

fn words(line: &str) -> Vec<String> {
    crate::commands::parse_command_line(line)
}

/// Sessions of a pretend server: A (the one the line runs in) and B.
fn other(spec: &str) -> bool {
    let s = crate::cli::strip_exact_match_prefix(spec);
    s == "B" || s == "$2"
}

#[test]
fn the_router_serves_the_moves_and_rename_session_by_every_name() {
    for name in [
        "break-pane", "breakp", "join-pane", "joinp", "move-pane", "movep",
        "move-window", "movew", "swap-window", "swapw", "rename-session", "rename",
    ] {
        assert!(router::is_supported(name), "{name}");
    }
    assert_eq!(router::first_unsupported("break-pane -d ; swap-window -s 1 -t 2 ; rename-session x"), None);
    // what is left of the family stays refused
    for name in ["link-window", "linkw", "unlink-window", "unlinkw"] {
        assert!(!router::is_supported(name), "{name}");
    }
}

#[test]
fn every_move_has_its_canonical_name() {
    assert_eq!(move_command("breakp"), Some("break-pane"));
    assert_eq!(move_command("joinp"), Some("join-pane"));
    assert_eq!(move_command("movep"), Some("move-pane"));
    assert_eq!(move_command("movew"), Some("move-window"));
    assert_eq!(move_command("swapw"), Some("swap-window"));
    assert_eq!(move_command("swap-pane"), None);
    assert_eq!(move_command("rename-session"), None);
    assert_eq!(move_command("link-window"), None);
}

#[test]
fn source_and_target_are_read_as_getopt_reads_them() {
    assert_eq!(source_and_target(&words("move-window -s A:1 -t B:2")), vec!["A:1", "B:2"]);
    assert_eq!(source_and_target(&words("move-window -dsB:1 -t :2")), vec!["B:1", ":2"]);
    assert_eq!(source_and_target(&words("swap-window -d -s=B:1 -t 2")), vec!["B:1", "2"]);
    assert_eq!(source_and_target(&words("break-pane -n x -P -F '#{window_index}' -s :0.1")), vec![":0.1"]);
    // -n and -F take values: a -s inside them is not a source
    assert_eq!(source_and_target(&words("break-pane -n -s -F -t")), Vec::<String>::new());
    // after `--` or the first operand nothing is a flag
    assert_eq!(source_and_target(&words("move-window -- -s B:1")), Vec::<String>::new());
    assert_eq!(source_and_target(&words("join-pane -h -l 10 -s B:1 -t :0")), vec!["B:1", ":0"]);
}

#[test]
fn only_an_explicit_session_part_names_a_session() {
    assert_eq!(session_part("B:1"), Some("B".into()));
    assert_eq!(session_part("=B:1.2"), Some("=B".into()));
    assert_eq!(session_part("$2"), Some("$2".into()));
    assert_eq!(session_part("$2:0"), Some("$2".into()));
    assert_eq!(session_part(":1"), None);
    assert_eq!(session_part("=:1"), None);
    assert_eq!(session_part("1"), None);
    assert_eq!(session_part("w1"), None);
    assert_eq!(session_part("%3"), None);
    assert_eq!(session_part("@2"), None);
}

#[test]
fn a_move_naming_another_session_is_refused_with_its_name() {
    let none = |_: &str| None;
    for (line, want) in [
        ("move-window -s B:0 -t :6", "move-window"),
        ("movew -s A:1 -t =B:5", "move-window"),
        ("swap-window -s :0 -t B:1", "swap-window"),
        ("swapw -t $2:1", "swap-window"),
        ("break-pane -s B:0.1", "break-pane"),
        ("break-pane -s :0.1 -t B:4", "break-pane"),
        ("join-pane -s B:0.1 -t :0", "join-pane"),
        ("joinp -s :1 -t B:0", "join-pane"),
        ("move-pane -s B:0.1 -t :0", "move-pane"),
        ("new-window ; move-window -s B:0", "move-window"),
        // the CLI's break-pane line: value flags before -s are skipped
        ("break-pane -d -P -F '#{window_index}:#{window_name}' -n broke -s =B:0.1", "break-pane"),
    ] {
        assert_eq!(cross_session_in_line(line, none, other).as_deref(), Some(want), "{line}");
    }
}

#[test]
fn a_move_inside_its_session_is_let_through() {
    let none = |_: &str| None;
    for line in [
        "move-window -s A:2 -t A:7",
        "move-window -s :2 -t :7",
        "move-window -r",
        "swap-window -s 1 -t 2",
        "break-pane -d -n x",
        "join-pane -s %3 -t @2",
        "join-pane -s w1 -t :0",
        "move-pane -s Bogus:1 -t :0", // names no session of the server: the handler's error
        "rename-session B",
        "swap-pane -s B:0 -t :0", // not one of these commands
        "link-window -s B:0 -t :3",
    ] {
        assert_eq!(cross_session_in_line(line, none, other), None, "{line}");
    }
}

#[test]
fn an_alias_cannot_carry_a_cross_session_move_in() {
    let alias = |name: &str| match name {
        "mv" => Some("move-window -s B:0 -t :4".to_string()),
        "two" => Some("list-windows ; swap-window -s :1 -t B:1".to_string()),
        "ok" => Some("move-window -r".to_string()),
        _ => None,
    };
    assert_eq!(cross_session_in_line("mv", alias, other).as_deref(), Some("move-window"));
    assert_eq!(cross_session_in_line("send-keys x ; two", alias, other).as_deref(), Some("swap-window"));
    assert_eq!(cross_session_in_line("ok", alias, other), None);
}

#[test]
fn the_refused_requests_no_longer_name_the_served_moves() {
    // A served request never reaches the refusal; its old name would only
    // hide a regression that sent it there.
    let (tx, _rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let req = CtrlReq::MoveWindow {
        src: None, dst: None, detach: false, kill: false, renumber: true, after: false, before: false, resp: tx,
    };
    assert_eq!(super::super::refused::command_name(&req), Some("this command"));
    assert_eq!(super::super::refused::command_name(&CtrlReq::RenameSession("x".into())), Some("this command"));
}


#[test]
fn rename_session_dash_t_names_the_session_it_renames() {
    use crate::server::shared::route::{sibling_for_line, SessionRef};
    let r = vec![
        SessionRef { sid: 1, name: "A", base: "ns__A" },
        SessionRef { sid: 2, name: "B", base: "ns__B" },
    ];
    // tmux reads rename-session's -t as a session: on A's listener it renames B
    assert_eq!(sibling_for_line("rename-session -t B BX", 1, &r), Some(2));
    assert_eq!(sibling_for_line("rename -t =B BX", 1, &r), Some(2));
    assert_eq!(sibling_for_line("rename-session -t B: BX", 1, &r), Some(2));
    // its own name, or none, stays where it is
    assert_eq!(sibling_for_line("rename-session -t A AX", 1, &r), None);
    assert_eq!(sibling_for_line("rename-session AX", 1, &r), None);
    // the moves are never moved to another session, they are refused there
    assert_eq!(sibling_for_line("move-window -s B:1 -t B:3", 1, &r), None);
}
