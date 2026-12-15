// Round 27: the input paths of a shared server (#798). Pure parts only:
// nothing here opens a socket or starts a server.

use super::router::{self, Opening};

const CAP: &str = crate::run_shell::AUTH_CAPABILITY;

#[test]
fn a_cli_run_shell_auth_line_authenticates_with_its_capability() {
    // The CLI run-shell opens with `AUTH <key> <capability>` and waits for the
    // handler's acknowledgement (run_shell::negotiate). Its key used to read
    // as "<key> <capability>", so the peek never matched it and waited out
    // its 2 s deadline.
    let line = format!("AUTH abc {}\n", CAP);
    assert!(router::opening_authenticates(line.as_bytes(), "abc"));
    assert!(router::opening_negotiates_run_shell(line.as_bytes(), "abc"));
    let crlf = format!("AUTH abc {}\r\n", CAP);
    assert!(router::opening_negotiates_run_shell(crlf.as_bytes(), "abc"));
}

#[test]
fn the_capability_never_stands_in_for_a_wrong_key() {
    let line = format!("AUTH nope {}\n", CAP);
    assert!(!router::opening_authenticates(line.as_bytes(), "abc"));
    assert!(!router::opening_negotiates_run_shell(line.as_bytes(), "abc"));
    // The capability glued to the key is not the capability.
    let glued = format!("AUTH abc{}\n", CAP);
    assert!(!router::opening_authenticates(glued.as_bytes(), "abc"));
    // The capability alone is not a key.
    let bare = format!("AUTH {}\n", CAP);
    assert!(!router::opening_negotiates_run_shell(bare.as_bytes(), ""));
}

#[test]
fn a_plain_auth_line_is_not_a_run_shell_negotiation() {
    assert!(router::opening_authenticates(b"AUTH abc\n", "abc"));
    assert!(!router::opening_negotiates_run_shell(b"AUTH abc\n", "abc"));
    // Not whole yet, or with more after it: not this opening.
    let partial = format!("AUTH abc {}", CAP);
    assert!(!router::opening_negotiates_run_shell(partial.as_bytes(), "abc"));
    let more = format!("AUTH abc {}\nlist-windows\n", CAP);
    assert!(!router::opening_negotiates_run_shell(more.as_bytes(), "abc"));
}

#[test]
fn an_opening_with_the_capability_keeps_the_plain_key() {
    let bytes = format!("AUTH abc {}\nlist-windows\n", CAP);
    assert_eq!(
        router::parse_opening(bytes.as_bytes()),
        Opening::Command { key: "abc".into(), line: "list-windows".into(), lines: 2 }
    );
}

#[test]
fn the_attached_clients_mouse_lines_are_served_one_shot() {
    // Each has a copied dispatch arm; a one shot connection answered them
    // with unknown command, so a scripted wheel, drag or click did nothing.
    for line in [
        "pane-scroll 3 up 5 5 0",
        "pane-hwheel 3 right 5 5 0",
        "mouse-down 10 4",
        "mouse-down-right 10 4",
        "mouse-down-middle 10 4",
        "mouse-drag 12 4",
        "mouse-move 12 4",
        "mouse-up 12 4",
        "mouse-up-right 12 4",
        "mouse-up-middle 12 4",
        "scroll-up 5 29 0 S",
        "scroll-down 5 29 0 S",
        "pane-mouse 3 0 1 1 M",
        "copy-drag-begin 3 1 1",
        "mouse-key MouseDown1Pane 3 1 1",
        "status-mouse 1 10",
        "mouse-forward 3 0 1 1 M",
        "split-sizes 0 40,40",
        "split-resize-done",
    ] {
        assert_eq!(router::first_unsupported(line), None, "{line}");
    }
}

#[test]
fn a_command_not_served_is_still_refused() {
    assert_eq!(router::first_unsupported("link-window -s a:1 -t b:"), Some("link-window".into()));
}
