// r27 (#798): the shared CLI's new-session parser behaves like the default
// mode's (main.rs new-session arm). Pure: nothing here starts a server.

use super::*;

fn words(s: &[&str]) -> Vec<String> {
    s.iter().map(|w| w.to_string()).collect()
}

#[test]
fn an_unknown_flag_is_skipped_as_the_default_parser_skips_it() {
    // #33: `new-session -d -L x -s y` must not answer "unknown option".
    let p = parse_new_session(&words(&["-d", "-Q", "-s", "y"])).expect("unknown flag skipped");
    assert!(p.detached);
    assert_eq!(p.args.name.as_deref(), Some("y"));
    let p = parse_new_session(&words(&["-dQ", "-s", "z"])).expect("unknown flag in a group skipped");
    assert!(p.detached);
    assert_eq!(p.args.name.as_deref(), Some("z"));
}

#[test]
fn e_is_validated_like_the_default_mode() {
    // #205: an invalid name and a missing `=` are refused with the default
    // parser's message; a good pair and an empty value are kept.
    let err = parse_new_session(&words(&["-d", "-s", "b", "-e", "123BAD=x"])).unwrap_err();
    assert!(err.contains("invalid") && err.contains("environment variable"), "{err}");
    let err = parse_new_session(&words(&["-d", "-s", "b", "-e", "NOEQUALS"])).unwrap_err();
    assert!(err.contains("invalid"), "{err}");
    let p = parse_new_session(&words(&["-d", "-e", "A=1", "-e", "EMPTY="])).unwrap();
    assert_eq!(p.args.env, vec![("A".to_string(), "1".to_string()), ("EMPTY".to_string(), String::new())]);
}

#[test]
fn the_control_flag_maps_to_the_default_modes_number() {
    assert_eq!(control_code(None), 0);
    assert_eq!(control_code(Some("-C")), 1);
    assert_eq!(control_code(Some("-CC")), 2);
}

// r27-shC (test_pr780_command_list F and H in shared mode): the commands after
// `new-session` in a CLI list were read as its pane command, so the list never
// ran and an attached session's pane got `; split-window ...` as its program.

#[test]
fn a_new_session_list_is_cut_to_new_session_and_keeps_the_rest() {
    let argv = words(&["psmux", "-L", "ns", "new-session", "-d", "-s", "n1", "-P", "-F", "made:#{session_name}",
        ";", "split-window", "-t", "n1", r"\;", "display-message", "-p", "#{window_panes}"]);
    let (cut, list) = split_new_session_list(&argv);
    assert_eq!(cut, words(&["psmux", "-L", "ns", "new-session", "-d", "-s", "n1", "-P", "-F", "made:#{session_name}"]));
    let list = list.expect("a list");
    assert_eq!(list.globals, words(&["-L", "ns"]));
    assert_eq!(list.commands, vec![words(&["split-window", "-t", "n1"]), words(&["display-message", "-p", "#{window_panes}"])]);
    // The new session's words no longer carry the list as a pane command.
    let (_, rest, _) = split_command(&cut);
    let parsed = parse_new_session(&rest).unwrap();
    assert_eq!(parsed.args.command, None);
    assert_eq!(new_session_list_argv(&list), words(&["-L", "ns", "split-window", "-t", "n1", ";", "display-message", "-p", "#{window_panes}"]));
}

#[test]
fn no_list_and_control_mode_keep_the_whole_argv() {
    let plain = words(&["psmux", "new-session", "-d", "-s", "a"]);
    assert_eq!(split_new_session_list(&plain), (plain.clone(), None));
    // Data ending in `;` is not a separator.
    let data = words(&["psmux", "new-session", "-d", "-s", "a", "echo", "x;"]);
    assert_eq!(split_new_session_list(&data), (data.clone(), None));
    // -C/-CC reads its commands from stdin (main.rs split_command_list_args).
    let control = words(&["psmux", "-CC", "new-session", "-s", "a", ";", "set", "-g", "@x", "1"]);
    assert_eq!(split_new_session_list(&control), (control.clone(), None));
}

#[test]
fn a_glued_global_flag_stays_a_global() {
    let argv = words(&["psmux", "-Lns", "new", "-d", ";", "set", "-g", "@x", "1"]);
    let (cut, list) = split_new_session_list(&argv);
    assert_eq!(cut, words(&["psmux", "-Lns", "new", "-d"]));
    assert_eq!(list.unwrap().globals, words(&["-Lns"]));
}
