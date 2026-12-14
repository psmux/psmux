// #798 round 25: a hook's server wide write reaches every session of a shared
// server. Unit level: which hook commands count as server wide writes, and
// that nothing is spread outside a shared server's loop (the default mode
// path is untouched). The delivery itself is covered by
// tests/test_issue798_shared_hook_writes.ps1.

use super::*;

#[test]
fn the_writes_of_a_hook_line_are_its_server_wide_commands_without_target() {
    let w = router::global_writes("setenv -g HW_ENV fromhook ; set-hook -g after-select-window 'set -g @hw_chain yes' ; bind-key F9 display hwbound");
    assert_eq!(w.len(), 3, "{w:?}");
    assert!(w[0].starts_with("setenv -g") && w[0].contains("HW_ENV") && w[0].contains("fromhook"), "{w:?}");
    assert!(w[1].starts_with("set-hook -g") && w[1].contains("after-select-window") && w[1].contains("@hw_chain"), "{w:?}");
    assert!(w[2].starts_with("bind-key F9"), "{w:?}");
    let one = router::global_writes("set -g @hw_new yes");
    assert!(one.len() == 1 && one[0].starts_with("set -g") && one[0].contains("@hw_new"), "{one:?}");
}

#[test]
fn a_hook_line_that_writes_nothing_server_wide_spreads_nothing() {
    for line in ["display -p hi", "new-window -d", "set -t =B @local yes", "set-hook -t =C after-split-window 'set -g @x y'", "selectp -t :.+"] {
        assert!(router::global_writes(line).is_empty(), "{line}");
    }
}

#[test]
fn outside_a_shared_server_loop_a_hook_write_is_not_spread() {
    // No LOOP_GLOBALS on this thread: the call returns without delivering or
    // remembering anything, and does not panic.
    let mut app = AppState::new("hwunit".to_string());
    app.hook_depth = 1;
    spread_hook_writes(&app, "set -g @x y");
    assert!(LOOP_GLOBALS.with(|g| g.borrow().is_none()));
    // And the hook point in execute_command_string stays a no op there.
    assert!(!crate::server::shared::run_in_other_session(&app, &["set", "-g", "@x", "y"], "set -g @x y"));
}

// r27: a session made later gets the writes recorded before it as config
// lines (apply_replayed). They are recorded in the wire form, every operand
// double quoted, so they must mean what the listener makes of them.
fn replayed_into_new_session(wire: &str) -> AppState {
    let mut app = AppState::new("replayunit".to_string());
    let writes = router::global_writes(wire);
    assert!(!writes.is_empty(), "{wire}");
    apply_replayed(&mut app, &writes);
    app
}

#[test]
fn a_replayed_set_hook_keeps_its_hook_name_unquoted() {
    let app = replayed_into_new_session("set-hook -g \"session-created\" \"set -ga @sc x\"");
    let cmds = app.hooks.get("session-created").cloned().unwrap_or_default();
    assert_eq!(cmds.len(), 1, "hooks: {:?}", app.hooks.keys().filter(|k| k.contains("session-created")).collect::<Vec<_>>());
    assert!(cmds[0].contains("set -ga @sc x"), "{cmds:?}");
    assert!(!app.hooks.contains_key("\"session-created\""));
}

#[test]
fn a_replayed_set_with_a_trailing_target_stores_only_the_value() {
    let app = replayed_into_new_session("set -g \"@tagged\" \"value\" \"-t\" \"B:\"");
    assert_eq!(app.global_session_user_options.get("@tagged").map(String::as_str), Some("value"));
    let app = replayed_into_new_session("set -g @plain one");
    assert_eq!(app.global_session_user_options.get("@plain").map(String::as_str), Some("one"));
}

#[test]
fn a_replayed_value_keeps_spaces_hashes_and_quotes() {
    for (wire, want) in [
        ("set -g \"@f\" \"#{session_name} x\"", "#{session_name} x"),
        ("set -g \"@h\" \"#S\"", "#S"),
        ("set -g \"@q\" \"it's here\"", "it's here"),
        ("set -g \"@d\" \"say \\\"hi\\\"\"", "say \"hi\""),
        ("set -g \"@m\" \"-dash\"", "-dash"),
        ("set -ga \"@m2\" \"x\"", "x"),
    ] {
        let app = replayed_into_new_session(wire);
        let name = crate::commands::parse_command_line(wire)[2].clone();
        assert_eq!(app.global_session_user_options.get(&name).map(String::as_str), Some(want), "{wire}");
    }
}

#[test]
fn replayed_config_line_requotes_only_where_needed() {
    assert_eq!(replayed_config_line("set -g \"@x\" \"one\" \"-t\" \"A:\""), "set -g @x one");
    assert_eq!(replayed_config_line("set-hook -g \"session-created\" \"set -ga @sc x\""), "set-hook -g session-created 'set -ga @sc x'");
    assert_eq!(replayed_config_line("bind-key F9 display hi"), "bind-key F9 display hi");
}
