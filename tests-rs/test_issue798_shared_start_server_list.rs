// #798 step 3 (#897 D): the shared CLI reads the commands queued after
// `start-server` (src/server/shared/cli.rs `start_server_list`). The line is
// kept whole by `split_new_session_list` (`cli::split_cli_command_list`
// lists start-server among the commands that run their own queue), so a
// first version of the shared start-server saw no list and dropped it, as
// master did. Pure: no server.

use super::*;

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

#[test]
fn the_queued_commands_and_their_global_flags_are_read() {
    let args = argv(&["psmux", "-L", "ns", "start-server", ";", "set", "-g", "exit-empty", "off", ";", "new-session", "-d", "-s", "z"]);
    let list = start_server_list(&args).expect("a list");
    assert_eq!(list.globals, argv(&["-L", "ns"]));
    assert_eq!(list.commands, vec![argv(&["set", "-g", "exit-empty", "off"]), argv(&["new-session", "-d", "-s", "z"])]);
}

#[test]
fn a_backslash_separator_and_the_short_names_work_too() {
    let args = argv(&["psmux", "-f", "NUL", "start", "\\;", "display-message", "-p", "x"]);
    let list = start_server_list(&args).expect("a list");
    assert_eq!(list.globals, argv(&["-f", "NUL"]));
    assert_eq!(list.commands, vec![argv(&["display-message", "-p", "x"])]);
}

#[test]
fn a_plain_start_server_has_no_list() {
    assert!(start_server_list(&argv(&["psmux", "-L", "ns", "start-server"])).is_none());
    assert!(start_server_list(&argv(&["psmux", "start-server", ";"])).is_none());
}

#[test]
fn split_new_session_list_still_keeps_a_start_server_line_whole() {
    // why start_server_list exists: the general splitter leaves it alone
    let args = argv(&["psmux", "start-server", ";", "set", "-g", "@x", "1"]);
    let (cut, list) = split_new_session_list(&args);
    assert_eq!(cut, args);
    assert!(list.is_none());
}
