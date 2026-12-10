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
