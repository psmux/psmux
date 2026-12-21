// `new-session -t`: the group a new session joins (cmd-new-session.c:142-160
// and :313-325 at tmux tag 3.8).
use super::*;

#[test]
fn a_target_in_no_group_names_the_group_and_joins_it() {
    let join = decide("a", "ns__a", TargetState::Live(None));
    assert_eq!(join, Join { group: "a".into(), mark: Some("ns__a".into()) });
}

#[test]
fn a_target_in_a_group_brings_the_new_session_into_that_group() {
    let join = decide("b", "ns__b", TargetState::Live(Some("a".into())));
    assert_eq!(join, Join { group: "a".into(), mark: None });
}

#[test]
fn no_such_session_makes_a_group_of_that_name() {
    let join = decide("nope", "ns__nope", TargetState::Missing);
    assert_eq!(join, Join { group: "nope".into(), mark: None });
}

#[test]
fn an_exact_or_window_target_still_names_the_session() {
    assert_eq!(target_session_name("=a"), "a");
    assert_eq!(target_session_name("a:"), "a");
    assert_eq!(target_session_name("a:1.0"), "a");
    let join = decide("=a", "a", TargetState::Live(None));
    assert_eq!(join.group, "a");
}

#[test]
fn a_reply_without_a_group_is_none() {
    assert_eq!(group_from_reply(""), None);
    assert_eq!(group_from_reply("\n"), None);
    assert_eq!(group_from_reply("OK\n"), None);
    assert_eq!(group_from_reply("ERROR: invalid option: session-group\n"), None);
    assert_eq!(group_from_reply("work\n"), Some("work".into()));
}

#[test]
fn the_calling_server_is_read_from_its_own_state() {
    // No registry entry exists for this base, so a lookup over the wire would
    // say Missing; the caller's own state must win.
    let base = "test-session-group-join-own-9f2c";
    let join = resolve(None, base, Some((base, None)));
    assert_eq!(join, Join { group: base.into(), mark: Some(base.into()) });
    let join = resolve(None, base, Some((base, Some("g"))));
    assert_eq!(join, Join { group: "g".into(), mark: None });
}
