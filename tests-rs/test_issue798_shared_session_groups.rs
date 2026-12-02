// #798 stage 3: session groups in the shared server (src/server/shared/groups.rs).
// Pure: membership, the current/last window fix up, naming, group formats.

use super::*;
use crate::types::NO_LAST_WINDOW as NONE;

#[test]
fn join_by_session_makes_group_named_after_target() {
    let mut g = Groups::new();
    let (name, holder) = g.join(Some(1), "a", 2);
    assert_eq!(name, "a");
    assert_eq!(holder, 1);
    assert_eq!(g.members(1), vec![1, 2]);
    assert_eq!(g.members(2), vec![1, 2]);
    assert!(g.is_borrower(2));
    assert!(!g.is_borrower(1));
    assert_eq!(g.holder_of(2), 1);
}

#[test]
fn join_member_of_group_joins_that_group_keeping_its_name() {
    let mut g = Groups::new();
    g.join(Some(1), "a", 2);
    // -t b (a member) joins group "a", as tmux session_group_contains.
    let (name, holder) = g.join(Some(2), "b", 3);
    assert_eq!(name, "a");
    assert_eq!(holder, 1);
    assert_eq!(g.members(3), vec![1, 2, 3]);
    assert_eq!(g.others(2), vec![1, 3]);
}

#[test]
fn join_unknown_target_makes_named_group_held_by_new_session() {
    let mut g = Groups::new();
    let (name, holder) = g.join(None, "grp", 5);
    assert_eq!((name.as_str(), holder), ("grp", 5));
    assert!(!g.is_borrower(5));
    let (name, holder) = g.join(None, "grp", 6);
    assert_eq!((name.as_str(), holder), ("grp", 5));
    assert_eq!(g.members(6), vec![5, 6]);
}

#[test]
fn ungrouped_session_is_its_own_holder() {
    let g = Groups::new();
    assert_eq!(g.holder_of(9), 9);
    assert_eq!(g.members(9), vec![9]);
    assert!(g.others(9).is_empty());
    assert!(g.of(9).is_none());
}

#[test]
fn leave_of_holder_hands_windows_to_next_member() {
    let mut g = Groups::new();
    g.join(Some(1), "a", 2);
    g.join(Some(1), "a", 3);
    assert_eq!(g.leave(1), Some(2));
    assert_eq!(g.holder_of(3), 2);
    assert_eq!(g.members(2), vec![2, 3]);
    // a borrower leaving hands nothing over
    assert_eq!(g.leave(3), None);
    // tmux keeps a group of one (session_group_remove only frees it empty)
    assert_eq!(g.of(2).map(|x| x.name.as_str()), Some("a"));
    assert_eq!(g.leave(2), None);
    assert!(g.by_name("a").is_none());
}

#[test]
fn fix_position_keeps_current_window_by_id() {
    // window @5 inserted before the member's current @7
    assert_eq!(fix_position(&[3, 7], &[3, 5, 7], 1, 0), (2, 0));
    // nothing changed
    assert_eq!(fix_position(&[3, 7], &[3, 7], 1, NONE), (1, NONE));
}

#[test]
fn fix_position_current_killed_goes_to_last_window() {
    // current @7 killed, last window @3 exists: go there, last cleared
    assert_eq!(fix_position(&[3, 5, 7], &[3, 5], 2, 0), (0, NONE));
}

#[test]
fn fix_position_current_killed_no_last_goes_previous() {
    assert_eq!(fix_position(&[3, 5, 7], &[3, 7], 1, NONE), (0, NONE));
    // first window killed, previous wraps to the end
    assert_eq!(fix_position(&[3, 5, 7], &[5, 7], 0, NONE), (1, NONE));
}

#[test]
fn fix_position_last_window_killed_is_cleared() {
    assert_eq!(fix_position(&[3, 5, 7], &[5, 7], 2, 0), (1, NONE));
}

#[test]
fn fix_position_empty_list() {
    assert_eq!(fix_position(&[3], &[], 0, NONE), (0, NONE));
}

#[test]
fn grouped_names_and_target_spec() {
    assert_eq!(grouped_session_name("a", 4), "a-4");
    assert_eq!(target_spec("a:"), "a");
    assert_eq!(target_spec(" =a "), "=a");
}

#[test]
fn substitute_group_formats() {
    let v = GroupView {
        size: 3,
        names: vec!["a".into(), "b".into(), "a-3".into()],
        attached: 2,
        attached_names: vec!["a".into(), "b".into()],
    };
    assert_eq!(
        substitute("#{session_group_size}|#{session_group_list}|#{session_group_attached}|#{session_group_attached_list}|#{session_group_many_attached}", &v),
        "3|a#,b#,a-3|2|a#,b|1"
    );
    assert_eq!(substitute("#{session_name}", &v), "#{session_name}");
}

#[test]
fn group_fmt_uses_current_view_only_when_set() {
    set_current_view(None);
    assert_eq!(group_fmt("#{session_group_size}"), "#{session_group_size}");
    set_current_view(Some(GroupView { size: 2, ..Default::default() }));
    assert_eq!(group_fmt("#{session_group_size}"), "2");
    set_current_view(None);
}
