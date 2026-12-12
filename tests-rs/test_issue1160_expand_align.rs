// #1160 follow up: plain choose-tree opens with every window expanded, and
// window and pane names are right aligned per depth (tmux mode_tree_align).

use super::*;
use RowKind::{Pane, Session, Window};

#[test]
fn plain_choose_tree_expands_windows() {
    // tmux window_tree_init: no -s and no -w is WINDOW_TREE_PANE.
    let none: [&str; 0] = [];
    assert!(chooser_expands_windows(&none));
    assert!(chooser_expands_windows(&["-Z"]));
    assert!(chooser_expands_windows(&["-F", "#{pane_title}"]));
    assert!(chooser_expands_windows(&["switch-client -t '%%'"]));
}

#[test]
fn w_and_s_open_collapsed() {
    assert!(!chooser_expands_windows(&["-w"]));
    assert!(!chooser_expands_windows(&["-Zw"]));
    assert!(!chooser_expands_windows(&["-wZ"]));
    assert!(!chooser_expands_windows(&["-s"]));
    assert!(!chooser_expands_windows(&["-Z", "-w"]));
}

#[test]
fn a_flag_value_or_the_template_is_not_a_w() {
    // -F's value and the template are not flags, and -- ends the flags.
    assert!(chooser_expands_windows(&["-F", "-w"]));
    assert!(chooser_expands_windows(&["-f", "-s"]));
    assert!(chooser_expands_windows(&["--", "-w"]));
    assert!(!chooser_expands_windows(&["-F", "x", "-w"]));
}

#[test]
fn directive_carries_expand_and_keeps_old_lines_without_it() {
    assert_eq!(directive_line_opts(ChooserKind::Tree, None, None, false), "CHOOSE-TREE");
    assert_eq!(
        directive_line_opts(ChooserKind::Tree, Some("t"), None, false),
        directive_line(ChooserKind::Tree, Some("t"))
    );
    let line = directive_line_opts(ChooserKind::Tree, None, None, true);
    assert_eq!(parse_directive_opts(&line), Some((ChooserKind::Tree, None, None, true)));
    let line = directive_line_opts(ChooserKind::Tree, Some("kill-window -t '%%'"), Some("R"), true);
    assert_eq!(
        parse_directive_opts(&line),
        Some((ChooserKind::Tree, Some("kill-window -t '%%'".to_string()), Some("R".to_string()), true))
    );
    // A -F line from a server without expand still reads as collapsed.
    assert_eq!(
        parse_directive_opts("CHOOSE-TREE {\"template\":null,\"format\":\"x\"}"),
        Some((ChooserKind::Tree, None, Some("x".to_string()), false))
    );
    // The older readers still get kind, template and format.
    assert_eq!(parse_directive_full(&line).map(|(k, _, f)| (k, f)), Some((ChooserKind::Tree, Some("R".to_string()))));
}

#[test]
fn window_names_right_align_to_the_widest_index() {
    let rows = [
        (Session, "demo: 4 windows (attached)"),
        (Window, "  0: pwsh"),
        (Window, "  2: pwsh*: \"x: y\""),
        (Window, "  10: pwsh-"),
    ];
    assert_eq!(
        align_row_labels(&rows),
        vec!["demo: 4 windows (attached)", "   0: pwsh", "   2: pwsh*: \"x: y\"", "  10: pwsh-"]
    );
}

#[test]
fn panes_align_on_their_own_depth() {
    let rows = [
        (Session, "s: 1 windows"),
        (Window, "  0: pwsh"),
        (Pane, "    0: pwsh"),
        (Pane, "    11: pwsh*"),
    ];
    assert_eq!(
        align_row_labels(&rows),
        vec!["s: 1 windows", "  0: pwsh", "     0: pwsh", "    11: pwsh*"]
    );
}

#[test]
fn same_width_names_and_sessions_are_unchanged() {
    let rows = [(Session, "10: 3 windows"), (Window, "  0: a"), (Window, "  1: b")];
    assert_eq!(align_row_labels(&rows), vec!["10: 3 windows", "  0: a", "  1: b"]);
}

#[test]
fn an_older_servers_bare_pane_title_is_left_alone() {
    let rows = [(Window, "  10: pwsh (2 panes)"), (Pane, "    my title"), (Pane, "    C:\\x")];
    assert_eq!(align_row_labels(&rows), vec!["  10: pwsh (2 panes)", "    my title", "    C:\\x"]);
}
