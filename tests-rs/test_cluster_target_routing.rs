// A `-t` inside a flag cluster (`show -wt s`, `display -pt s`) was left
// whole by the CLI normalizer. Routing looks for a `-t` word, so the command
// reached the namespace's LATEST session instead of `s`: once a second
// session existed, `show -wt rc2` listed rc3's window options (an empty
// listing) and `set -w` values on rc2 seemed lost. tmux's getopt reads the
// cluster as `-w -t s`.

use crate::cli::normalize_attached_target_flag;

fn norm(args: &[&str]) -> Vec<String> {
    normalize_attached_target_flag(args.iter().map(|s| s.to_string()).collect())
}

#[test]
fn cluster_ending_in_t_takes_the_next_word() {
    assert_eq!(
        norm(&["psmux", "show-options", "-wt", "rc2"]),
        vec!["psmux", "show-options", "-w", "-t", "rc2"]
    );
    assert_eq!(
        norm(&["psmux", "display-message", "-pt", "rc2", "#S"]),
        vec!["psmux", "display-message", "-p", "-t", "rc2", "#S"]
    );
    assert_eq!(
        norm(&["psmux", "list-panes", "-st", "rc2", "-F", "#S"]),
        vec!["psmux", "list-panes", "-s", "-t", "rc2", "-F", "#S"]
    );
}

#[test]
fn cluster_with_attached_target_value() {
    assert_eq!(
        norm(&["psmux", "show-options", "-wtrc2"]),
        vec!["psmux", "show-options", "-w", "-t", "rc2"]
    );
    assert_eq!(
        norm(&["psmux", "show-options", "-gwvt", "s:1", "monitor-silence"]),
        vec!["psmux", "show-options", "-gwv", "-t", "s:1", "monitor-silence"]
    );
}

#[test]
fn a_t_after_another_value_flag_is_that_flags_value() {
    // `-Ft` is -F with the format "t": no target at all.
    assert_eq!(
        norm(&["psmux", "display-message", "-pFt", "x"]),
        vec!["psmux", "display-message", "-pFt", "x"]
    );
}

#[test]
fn plain_forms_are_unchanged() {
    assert_eq!(
        norm(&["psmux", "show-options", "-w", "-t", "rc2"]),
        vec!["psmux", "show-options", "-w", "-t", "rc2"]
    );
    assert_eq!(
        norm(&["psmux", "kill-session", "-tname"]),
        vec!["psmux", "kill-session", "-t", "name"]
    );
    // An operand ends the flags: a later `-wt` is data.
    assert_eq!(
        norm(&["psmux", "set-option", "@k", "-wt"]),
        vec!["psmux", "set-option", "@k", "-wt"]
    );
}

#[test]
fn the_routing_target_is_found_after_the_split() {
    let args = norm(&["psmux", "-L", "ns", "show-options", "-wt", "rc2"]);
    let index = crate::process_command_index(&args).expect("command");
    let position = crate::process_target_position(&args, index).expect("a -t word");
    assert_eq!(args[position + 1], "rc2");
}
