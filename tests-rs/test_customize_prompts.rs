// customize-mode: the prompts over the list (value, search, filter), and the
// rows a search or a move lands on.

use super::*;
use crate::choose_tree::SearchDir::{Backward, Forward};

fn app() -> AppState {
    let mut app = AppState::new("cust".to_string());
    open(&mut app);
    app
}

fn name(app: &AppState) -> String {
    match &app.mode {
        Mode::CustomizeMode { options, selected, .. } => options[*selected].0.clone(),
        _ => panic!("customize-mode is closed"),
    }
}

fn shown(app: &AppState) -> Vec<String> {
    match &app.mode {
        Mode::CustomizeMode { options, filter, .. } => {
            visible(options, filter).into_iter().map(|i| options[i].0.clone()).collect()
        }
        _ => panic!("customize-mode is closed"),
    }
}

/// The open prompt, its text with `|` for the cursor.
fn prompt(app: &AppState) -> Option<(CustomizePrompt, String)> {
    match &app.mode {
        Mode::CustomizeMode { prompt, edit, .. } => prompt.map(|p| {
            let at = cursor_byte(edit.text(), edit.back());
            (p, format!("{}|{}", &edit.text()[..at], &edit.text()[at..]))
        }),
        _ => panic!("customize-mode is closed"),
    }
}

fn select(app: &mut AppState, option: &str) {
    let Mode::CustomizeMode { options, selected, .. } = &mut app.mode else { panic!() };
    *selected = options.iter().position(|o| o.0 == option).unwrap();
}

/// Open the value of `status-left`, set to `value`, and press the keys: a
/// key name, `=text` for typed text, `+text` for a paste.
fn edit(app: &mut AppState, value: &str, keys: &[&str]) -> String {
    let _ = cancel(app);
    select(app, "status-left");
    let Mode::CustomizeMode { options, selected, .. } = &mut app.mode else { panic!() };
    options[*selected].1 = value.to_string();
    assert!(open_prompt(app, CustomizePrompt::Value));
    for key in keys {
        let done = if let Some(text) = key.strip_prefix('=') {
            edit_text(app, text)
        } else if let Some(text) = key.strip_prefix('+') {
            edit_paste(app, text)
        } else {
            edit_key(app, key)
        };
        assert_eq!(done, Submitted::Redraw, "{key}");
    }
    prompt(app).unwrap().1
}

fn search(app: &mut AppState, text: &str) {
    assert!(open_prompt(app, CustomizePrompt::Search));
    edit_text(app, text);
    assert_eq!(submit(app), Submitted::Redraw);
}

#[test]
fn the_value_prompt_starts_at_the_end_and_takes_the_editing_keys() {
    let app = &mut app();
    assert_eq!(edit(app, "abc", &[]), "abc|");
    assert_eq!(edit(app, "abc", &["=X"]), "abcX|");
    assert_eq!(edit(app, "abc", &["C-a", "=X"]), "X|abc");
    assert_eq!(edit(app, "abc", &["Left", "Left", "DC"]), "a|c");
    assert_eq!(edit(app, "abc", &["C-b", "BSpace"]), "a|c");
    assert_eq!(edit(app, "ls /usr/local", &["M-b", "=X"]), "ls /usr/X|local");
    assert_eq!(edit(app, "a b", &["C-u"]), "|");
    // The cursor counts characters, the frame bytes.
    assert_eq!(edit(app, "\u{65e5}\u{672c}x", &["C-b", "C-b", "=-"]), "\u{65e5}-|\u{672c}x");
}

#[test]
fn a_cut_belongs_to_its_prompt_and_c_y_falls_back_to_the_top_buffer() {
    let app = &mut app();
    let separators = app.word_separators.clone();
    app.word_separators = " ".into();
    assert_eq!(edit(app, "one two", &["C-w", "C-a", "C-y"]), "two|one ");
    assert_eq!(edit(app, "abc", &["C-y"]), "abc|");
    app.word_separators = separators;
}

#[test]
fn text_is_taken_as_it_is() {
    let app = &mut app();
    assert_eq!(edit(app, "", &["=a \"b\"  ; 'c' \\"]), "a \"b\"  ; 'c' \\|");
    assert_eq!(edit(app, "[]", &["Left", "+one"]), "[one|]");
}

#[test]
fn a_line_end_typed_or_pasted_is_enter() {
    // tmux takes a paste as the keys it is made of: its line end answers the
    // prompt, as Enter does (prompt.c:1446 at tag 3.8a).
    let app = &mut app();
    edit(app, "[]", &["Left"]);
    assert_eq!(edit_paste(app, "one\r\ntwo"), Submitted::Set("status-left".into(), "[one]".into()));
    assert_eq!(prompt(app), None);
    edit(app, "", &[]);
    assert_eq!(edit_text(app, "x\ry"), Submitted::Set("status-left".into(), "x".into()));
    assert_eq!(prompt(app), None);
}

#[test]
fn the_prompt_s_own_keys_answer_or_close_it() {
    let app = &mut app();
    edit(app, "a", &["=b"]);
    assert_eq!(edit_key(app, "Enter"), Submitted::Set("status-left".into(), "ab".into()));
    for close in ["Escape", "C-c", "C-g"] {
        edit(app, "a", &["=b"]);
        assert_eq!(edit_key(app, close), Submitted::Redraw, "{close}");
        assert_eq!(prompt(app), None, "{close}");
        assert_eq!(app.status_left, "ab", "{close} keeps the value");
    }
}

#[test]
fn status_keys_vi_has_a_command_mode_here_too() {
    // tmux 3.8a, `status-keys vi`: customize-mode's value prompt is a prompt
    // like any other (mode-tree.c:1798 at tag 3.8a), so Escape enters command
    // mode and `x` deletes.
    let app = &mut app();
    app.builtin_text_options.insert("status-keys".into(), "vi".into());
    assert_eq!(edit(app, "", &["=abc", "Escape", "=x"]), "ab|");
    assert_eq!(edit(app, "", &["=abc", "Escape", "=0iX"]), "X|abc");
    edit(app, "", &["=abc", "Escape"]);
    assert_eq!(edit_text(app, "q"), Submitted::Redraw);
    assert_eq!(prompt(app), None, "q closes in command mode");
}

#[test]
fn the_search_and_the_filter_walk_the_search_history() {
    // tmux 3.8a, measured: customize mode's search and filter are search
    // prompts (PROMPT_TYPE_SEARCH, mode-tree.c:1786 and :1799 at tag 3.8a),
    // so both walk the one search history the copy mode search walks. After
    // the search `status` and the filter `xyz`, C-s Up gives `xyz`, then
    // `status`, and an empty filter adds nothing.
    let app = &mut app();
    app.copy_search_history = vec!["line".into()];
    let answer = |app: &mut AppState, kind: CustomizePrompt, text: &str| {
        assert!(open_prompt(app, kind));
        assert_eq!(edit_key(app, "C-u"), Submitted::Redraw);
        assert_eq!(edit_text(app, text), Submitted::Redraw);
        assert_ne!(edit_key(app, "Enter"), Submitted::Nothing);
    };
    answer(app, CustomizePrompt::Search, "status");
    answer(app, CustomizePrompt::Filter, "xyz");
    answer(app, CustomizePrompt::Filter, "");
    assert_eq!(app.copy_search_history, ["line", "status", "xyz"]);

    assert!(open_prompt(app, CustomizePrompt::Search));
    edit_key(app, "Up");
    assert_eq!(prompt(app).unwrap().1, "xyz|");
    edit_key(app, "Up");
    assert_eq!(prompt(app).unwrap().1, "status|");
    edit_key(app, "Up");
    assert_eq!(prompt(app).unwrap().1, "line|", "the copy mode search is there too");
    let _ = cancel(app);

    // The value prompt walks the command history in tmux, which psmux keeps
    // in the client, so here Up leaves it as it is.
    assert_eq!(edit(app, "abc", &["Up"]), "abc|");
    // And the copy mode search sees what customize mode searched for.
    assert_eq!(app.copy_search_history.last().map(String::as_str), Some("xyz"));
}

#[test]
fn enter_sets_the_value_and_closes_the_prompt() {
    let app = &mut app();
    edit(app, "a  \"b\" ; c", &["=X"]);
    let want = "a  \"b\" ; cX".to_string();
    assert_eq!(submit(app), Submitted::Set("status-left".into(), want.clone()));
    assert_eq!(app.status_left, want);
    assert_eq!(prompt(app), None);
    assert!(app.user_set_options.contains("status-left"));
    assert_eq!(submit(app), Submitted::Nothing);
}

#[test]
fn a_refused_value_stays_in_the_prompt() {
    let app = &mut app();
    select(app, "escape-time");
    open_prompt(app, CustomizePrompt::Value);
    edit_key(app, "C-u");
    edit_text(app, "x");
    assert_eq!(submit(app), Submitted::Redraw);
    assert_eq!(prompt(app), Some((CustomizePrompt::Value, "x|".into())));
    assert!(app.status_message.as_ref().unwrap().0.starts_with("set-option: "));
}

#[test]
fn cancel_keeps_the_value_and_the_list() {
    let app = &mut app();
    let before = app.status_left.clone();
    edit(app, &before, &["=X"]);
    assert!(cancel(app));
    assert_eq!(app.status_left, before);
    assert_eq!(name(app), "status-left");
    assert!(!cancel(app));
    // With no prompt open, nothing is typed.
    assert_eq!(edit_text(app, "x"), Submitted::Nothing);
    assert_eq!(edit_key(app, "C-a"), Submitted::Nothing);
    assert_eq!(edit_paste(app, "x"), Submitted::Nothing);
    assert!(!edit_update(app, "x".into()));
}

#[test]
fn the_list_stays_put_while_a_prompt_is_open() {
    let app = &mut app();
    let first = name(app);
    open_prompt(app, CustomizePrompt::Search);
    assert!(!navigate(app, 5));
    assert!(!open_prompt(app, CustomizePrompt::Value));
    assert_eq!(reset(app), None);
    assert!(!search_again(app, Forward));
    assert_eq!(name(app), first);
}

#[test]
fn search_wraps_and_repeats_both_ways() {
    let app = &mut app();
    let hits: Vec<String> = shown(app).into_iter().filter(|n| n.contains("status-left")).collect();
    assert!(hits.len() > 2);
    search(app, "status-left");
    assert_eq!(name(app), hits[0]);
    for want in hits[1..].iter().chain(&hits[..1]) {
        search_again(app, Forward);
        assert_eq!(&name(app), want);
    }
    search_again(app, Backward);
    assert_eq!(&name(app), hits.last().unwrap());
}

#[test]
fn a_search_without_a_hit_or_without_text_moves_nothing() {
    let app = &mut app();
    select(app, "status-left");
    search(app, "Status");
    assert_eq!(name(app), "status-left");
    search(app, "status-r");
    assert_eq!(name(app), "status-right");
    // An empty search forgets the last one.
    select(app, "status-left");
    search(app, "");
    assert!(!search_again(app, Forward));
    assert_eq!(name(app), "status-left");
}

#[test]
fn search_and_moves_stay_inside_the_filter() {
    let app = &mut app();
    open_prompt(app, CustomizePrompt::Filter);
    edit_text(app, "STATUS-LEFT");
    submit(app);
    let rows = shown(app);
    assert!(rows.iter().all(|n| n.contains("status-left")) && rows.len() > 2);
    assert_eq!(name(app), rows[0]);
    navigate(app, 1);
    assert_eq!(name(app), rows[1]);
    navigate(app, i32::MAX);
    assert_eq!(&name(app), rows.last().unwrap());
    navigate(app, i32::MIN);
    assert_eq!(name(app), rows[0]);
    search(app, "mouse");
    assert_eq!(name(app), rows[0]);
    // The prompt starts as the filter.
    open_prompt(app, CustomizePrompt::Filter);
    assert_eq!(prompt(app).unwrap().1, "STATUS-LEFT|");
}

#[test]
fn a_filter_without_a_hit_leaves_no_row_to_edit_or_reset() {
    let app = &mut app();
    set_filter(app, "no such option".into());
    assert!(shown(app).is_empty());
    assert!(!open_prompt(app, CustomizePrompt::Value));
    assert_eq!(reset(app), None);
    assert!(!navigate(app, 1));
    set_filter(app, String::new());
    assert!(open_prompt(app, CustomizePrompt::Value));
}

#[test]
fn the_selected_row_is_drawn_on_a_screen_of_any_height() {
    for rows in 1..30 {
        for at in 0..60 {
            let first = scroll_to_show(10, at, rows);
            assert!(first <= at && at < first + rows, "row {at} of {rows} from {first}");
        }
    }
    assert_eq!(scroll_to_show(10, 15, 20), 10);
}

#[test]
fn the_frame_names_the_prompt_and_gives_the_cursor_in_bytes() {
    let app = &mut app();
    edit(app, "\u{65e5}x", &["Left"]);
    let json = crate::popup::serialize_popup_overlay(app);
    assert!(json.contains("\"customize_editing\":true,\"customize_cursor\":3,\"customize_prompt\":\"value\""), "{}", &json[..300]);
    cancel(app);
    open_prompt(app, CustomizePrompt::Search);
    let json = crate::popup::serialize_popup_overlay(app);
    assert!(json.contains("\"customize_editing\":false,\"customize_cursor\":0,\"customize_prompt\":\"search\""));
}

#[test]
fn a_character_with_ctrl_or_alt_is_not_the_list_s_plain_key() {
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    for (c, key) in [
        ('g', KeyCode::Esc),
        ('[', KeyCode::Esc),
        ('p', KeyCode::Up),
        ('n', KeyCode::Down),
        ('b', KeyCode::PageUp),
        ('f', KeyCode::PageDown),
    ] {
        assert_eq!(list_key(KeyCode::Char(c), CTRL), key, "C-{c}");
    }
    for c in "dcjkhlq1".chars() {
        assert_eq!(list_key(KeyCode::Char(c), CTRL), KeyCode::Null, "C-{c}");
    }
    for c in "dcgjkhlqGnpbf1".chars() {
        assert_eq!(list_key(KeyCode::Char(c), ALT), KeyCode::Null, "M-{c}");
    }
    assert_eq!(list_key(KeyCode::Char('q'), KeyModifiers::NONE), KeyCode::Esc);
    for c in "dcgjkhl1".chars() {
        assert_eq!(list_key(KeyCode::Char(c), KeyModifiers::NONE), KeyCode::Char(c));
    }
    assert_eq!(list_key(KeyCode::Char('G'), KeyModifiers::SHIFT), KeyCode::Char('G'));
    assert_eq!(list_key(KeyCode::Enter, KeyModifiers::NONE), KeyCode::Enter);
}
