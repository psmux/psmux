use super::*;

fn tab(line: &str, back: usize, aliases: &[&str]) -> (TabResult, String, usize) {
    let aliases: Vec<String> = aliases.iter().map(|a| a.to_string()).collect();
    let mut input = line.to_string();
    let mut back = back;
    let result = complete(&mut input, &mut back, || aliases);
    (result, input, back)
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
fn one_match_goes_in_with_a_space() {
    assert_eq!(tab("new-w", 0, &[]), (TabResult::Replaced, "new-window ".into(), 0));
}

#[test]
fn several_matches_put_in_their_common_prefix_first() {
    // tmux 3.8a measured: `sp` Tab gives `split`, from split-window and the
    // default aliases split-pane and splitp.
    let aliases = ["split-pane", "splitp"];
    assert_eq!(tab("sp", 0, &aliases), (TabResult::Replaced, "split".into(), 0));
}

#[test]
fn a_second_tab_lists_the_matches_sorted_by_bytes() {
    let aliases = ["split-pane", "splitp"];
    let (result, line, back) = tab("split", 0, &aliases);
    assert_eq!(result, TabResult::Matches(strings(&["split-pane", "split-window", "splitp"])));
    assert_eq!((line.as_str(), back), ("split", 0));
}

#[test]
fn the_list_for_s_starts_like_tmux_draws_it() {
    // tmux 3.8a measured on a 100 column client: `s` Tab shows
    // ` save-buffer select-layout select-pane select-window send-keys send-prefix server-access server-in`.
    // `server-in...` is the default alias server-info.
    let defaults = ["split-pane", "splitp", "server-info", "info", "choose-window", "choose-session"];
    let TabResult::Matches(list) = tab("s", 0, &defaults).0 else { panic!("expected a list") };
    assert!(display(&list).starts_with(
        " save-buffer select-layout select-pane select-window send-keys send-prefix server-access server-in"));
}

#[test]
fn alias_names_come_from_the_elements() {
    let names = alias_names(["zzfoo=display hi", "zzbar=display hi", "no-equals"]);
    assert_eq!(names, strings(&["zzfoo", "zzbar"]));
    let (result, _, _) = tab("zz", 0, &["zzfoo", "zzbar"]);
    assert_eq!(result, TabResult::Matches(strings(&["zzbar", "zzfoo"])));
}

#[test]
fn an_alias_that_is_also_a_command_is_listed_once() {
    let (result, line, _) = tab("kill-serv", 0, &["kill-server"]);
    assert_eq!((result, line.as_str()), (TabResult::Replaced, "kill-server "));
}

#[test]
fn the_first_word_completes_only_commands_and_aliases() {
    // tmux 3.8a measured: an option name or a layout name at the start of
    // the line stays as typed.
    assert_eq!(tab("status-k", 0, &[]).0, TabResult::Nothing);
    assert_eq!(tab("tile", 0, &[]).0, TabResult::Nothing);
}

#[test]
fn a_later_word_completes_commands_options_and_layouts() {
    // Each measured in tmux 3.8a.
    let aliases = ["split-pane", "splitp"];
    assert_eq!(tab("select-pane -t sp", 0, &aliases), (TabResult::Replaced, "select-pane -t split".into(), 0));
    // A leading space: the word is not at offset 0, so it is a later word.
    assert_eq!(tab(" new-w", 0, &[]), (TabResult::Replaced, " new-window ".into(), 0));
    assert_eq!(tab("set -g status-k", 0, &[]), (TabResult::Replaced, "set -g status-keys ".into(), 0));
    // `tiled` is also the start of the option tiled-layout-max-columns.
    assert_eq!(tab("selectl ti", 0, &[]), (TabResult::Replaced, "selectl tiled".into(), 0));
    assert_eq!(tab("selectl tiled", 0, &[]).0, TabResult::Matches(strings(&["tiled", "tiled-layout-max-columns"])));
    assert_eq!(tab("selectl even-h", 0, &[]), (TabResult::Replaced, "selectl even-horizontal ".into(), 0));
    // Only tmux's own spelling is in its options table.
    assert_eq!(tab("set cursor-c", 0, &[]), (TabResult::Replaced, "set cursor-colour ".into(), 0));
    // A name psmux does not implement still completes, as in tmux.
    assert_eq!(tab("set clear-on", 0, &[]), (TabResult::Replaced, "set clear-on-attach ".into(), 0));
    assert_eq!(tab("x zz", 0, &["zzfoo", "zzbar"]).0, TabResult::Matches(strings(&["zzbar", "zzfoo"])));
}

#[test]
fn a_later_word_lists_options_and_layouts_together() {
    // tmux 3.8a measured: `set -g status-l` Tab gives `status-left`, and a
    // second Tab lists the three options.
    assert_eq!(tab("set -g status-l", 0, &[]), (TabResult::Replaced, "set -g status-left".into(), 0));
    assert_eq!(
        tab("set -g status-left", 0, &[]).0,
        TabResult::Matches(strings(&["status-left", "status-left-length", "status-left-style"]))
    );
    assert_eq!(tab("selectl main-h", 0, &[]), (TabResult::Replaced, "selectl main-horizontal".into(), 0));
    assert_eq!(
        tab("selectl main-horizontal", 0, &[]).0,
        TabResult::Matches(strings(&["main-horizontal", "main-horizontal-mirrored"]))
    );
    // `set -g e` Tab Tab: options and layouts in one sorted list (tmux cut
    // the measured list at the edge after extended-keys).
    assert_eq!(
        tab("set -g e", 0, &[]).0,
        TabResult::Matches(strings(&[
            "editor", "escape-time", "even-horizontal", "even-vertical",
            "exit-empty", "exit-unattached", "extended-keys", "extended-keys-format",
        ]))
    );
}

#[test]
fn the_option_table_is_tmux_3_8a_s() {
    // 272 names in options-table.c at tag 3.8a, sorted, with no repeats and
    // none of the other spellings.
    assert_eq!(TMUX_OPTION_TABLE.len(), 272);
    assert!(TMUX_OPTION_TABLE.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(!TMUX_OPTION_TABLE.iter().any(|name| name.ends_with("-color") || name.ends_with("-colors")));
}

#[test]
fn the_aliases_are_only_asked_for_when_there_is_a_word() {
    let mut input = String::from("select-pane ");
    let mut back = 0;
    let result = complete(&mut input, &mut back, || panic!("asked for the aliases"));
    assert_eq!(result, TabResult::Nothing);
    let mut input = String::new();
    assert_eq!(complete(&mut input, &mut back, || panic!("asked for the aliases")), TabResult::Nothing);
}

#[test]
fn nothing_for_an_empty_line_a_space_or_no_match() {
    assert_eq!(tab("", 0, &[]).0, TabResult::Nothing);
    assert_eq!(tab("new ", 0, &[]).0, TabResult::Nothing);
    assert_eq!(tab("zzz", 0, &[]).0, TabResult::Nothing);
}

#[test]
fn the_word_runs_on_past_the_cursor() {
    // tmux 3.8a measured: `split-wx` with the cursor two to the left is the
    // word `split-wx`, which matches nothing.
    assert_eq!(tab("split-wx", 2, &[]), (TabResult::Nothing, "split-wx".into(), 2));
    // `new-w` with `in` after the cursor is the word `new-win`.
    assert_eq!(tab("new-win", 2, &[]), (TabResult::Replaced, "new-window ".into(), 0));
    // The cursor lands after the replacement, before what followed the word.
    assert_eq!(tab("new-win -d", 3, &[]), (TabResult::Replaced, "new-window  -d".into(), 3));
}

#[test]
fn a_cursor_at_the_start_completes_the_first_word() {
    // The character before the cursor is taken, and at the start there is
    // none, so tmux takes the first one (prompt.c:1004 to :1006).
    assert_eq!(tab("new-w", 5, &[]), (TabResult::Replaced, "new-window ".into(), 0));
}

#[test]
fn a_word_too_long_for_tmux_is_left_alone() {
    let long = "a".repeat(64);
    let alias = long.clone();
    let (result, _, _) = tab(&long[..63], 0, &[alias.as_str()]);
    assert_eq!(result, TabResult::Replaced);
    assert_eq!(tab(&long, 0, &[alias.as_str()]).0, TabResult::Nothing);
}

#[test]
fn the_common_prefix_never_cuts_a_character() {
    // Two aliases that differ in the second byte of one character.
    let (result, line, _) = tab("x", 0, &["x\u{e9}a", "x\u{e8}b"]);
    assert_eq!((result, line.as_str()), (TabResult::Matches(strings(&["x\u{e8}b", "x\u{e9}a"])), "x"));
    let (result, line, _) = tab("x", 0, &["x\u{e9}a", "x\u{e9}b"]);
    assert_eq!((result, line.as_str()), (TabResult::Replaced, "x\u{e9}"));
}

#[test]
fn every_command_in_the_table_completes_to_itself() {
    for (name, _, _) in crate::list_commands::COMMAND_TABLE {
        let (_, line, _) = tab(name, 0, &[]);
        // A name that starts another name lists both; any other goes in with
        // its space.
        assert!(line == format!("{} ", name) || line == *name, "{} gave {:?}", name, line);
    }
}

// Tab goes through the shared prompt editor, which completes only when the
// prompt says it is of the `command` type.

fn edit_tab(line: &str, aliases: Option<&[&str]>) -> (crate::copy_mode::PromptEdit, String) {
    let mut input = line.to_string();
    let mut back = 0;
    let aliases = aliases.map(|list| move || strings(list));
    let result = crate::copy_mode::prompt_edit_completing(
        &mut input, &mut back, &mut None, "", "Tab", || None, aliases,
    );
    (result, input)
}

#[test]
fn the_shared_editor_completes_at_a_command_prompt() {
    use crate::copy_mode::PromptEdit;
    assert_eq!(edit_tab("new-w", Some(&[])), (PromptEdit::Edited, "new-window ".to_string()));
    assert_eq!(edit_tab("zz", Some(&["zzfoo", "zzbar"])), (PromptEdit::Matches(strings(&["zzbar", "zzfoo"])), "zz".to_string()));
    // Nothing to complete still takes the key.
    assert_eq!(edit_tab("zzz", Some(&[])), (PromptEdit::Edited, "zzz".to_string()));
}

#[test]
fn the_shared_editor_leaves_tab_alone_at_any_other_prompt() {
    use crate::copy_mode::{prompt_edit, PromptEdit};
    assert_eq!(edit_tab("new-w", None), (PromptEdit::Other, "new-w".to_string()));
    let mut input = "new-w".to_string();
    let mut back = 0;
    assert_eq!(prompt_edit(&mut input, &mut back, &mut None, "", "Tab", || None), PromptEdit::Other);
    assert_eq!(input, "new-w");
}

#[test]
fn the_client_prompt_keys_hand_the_matches_on() {
    use crate::client::{command_prompt_key, command_prompt_key_completing, PromptKeyAction};
    use crossterm::event::{KeyCode, KeyModifiers};
    // split-pane and splitp are default command-alias names, not commands.
    let mut input = "split".to_string();
    let mut back = 0;
    let action = command_prompt_key_completing(
        &mut input, &mut back, &mut None, "", KeyCode::Tab, KeyModifiers::NONE, || None,
        Some(|| strings(&["split-pane", "splitp"])),
    );
    assert_eq!(action, PromptKeyAction::Matches(strings(&["split-pane", "split-window", "splitp"])));
    // Without the prompt type, Tab is a key the prompt has no use for.
    let action = command_prompt_key(&mut input, &mut back, &mut None, "", KeyCode::Tab, KeyModifiers::NONE, || None);
    assert_eq!((action, input.as_str()), (PromptKeyAction::Edited, "split"));
    // Shift+Tab and Ctrl+Tab are other keys.
    for mods in [KeyModifiers::SHIFT, KeyModifiers::CONTROL] {
        let mut input = "new-w".to_string();
        let action = command_prompt_key_completing(
            &mut input, &mut back, &mut None, "", KeyCode::Tab, mods, || None, Some(Vec::new),
        );
        assert_eq!((action, input.as_str()), (PromptKeyAction::Edited, "new-w"), "{:?}", mods);
    }
}

/// The columns of a 30 column row that hold an underlined cell, and the row's
/// text, after the matches for `line` are drawn with the cursor at column 8.
fn drawn(line: &str, back: usize, list: &[&str]) -> (Vec<u16>, String) {
    use ratatui::{backend::TestBackend, layout::Rect, style::{Modifier, Style}, Terminal};
    let mut terminal = Terminal::new(TestBackend::new(30, 1)).unwrap();
    let matches = ("split".to_string(), strings(list));
    terminal
        .draw(|f| {
            let inner = Rect { x: 1, y: 0, width: 28, height: 1 };
            crate::client::render_prompt_matches(f, inner, 8, Style::default(), Some(&matches), line, back);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let underlined = (0..30).filter(|x| buffer[(*x, 0)].modifier.contains(Modifier::UNDERLINED)).collect();
    let text: String = (0..30).map(|x| buffer[(x, 0)].symbol()).collect();
    (underlined, text.trim_end().to_string())
}

#[test]
fn only_the_matches_are_underlined() {
    // tmux 3.8a measured: `split` Tab draws
    // `:split\e[4m split-pane split-window splitp\e[0m`, so the underline stops
    // with the last name and does not run on to the edge.
    let (underlined, text) = drawn("split", 0, &["splitp"]);
    assert_eq!(text, "         splitp");
    assert_eq!(underlined, (8..15).collect::<Vec<u16>>());
    // A list that does not fit is cut at the edge of the box.
    let (underlined, text) = drawn("split", 0, &["split-pane", "split-window", "splitp"]);
    assert_eq!(text, "         split-pane split-win");
    assert_eq!(underlined, (8..29).collect::<Vec<u16>>());
    // Another line, or a cursor that is not at the end: no list.
    assert!(drawn("splitX", 0, &["splitp"]).0.is_empty());
    assert!(drawn("split", 1, &["splitp"]).0.is_empty());
}
