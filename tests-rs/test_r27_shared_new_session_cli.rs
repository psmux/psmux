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
