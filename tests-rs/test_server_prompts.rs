// The server's copy mode prompts take their keys, typed text and pastes
// through the prompt every prompt shares (crate::prompt::Prompt), as the
// client's prompts do: `status-keys vi`, the history, and the paste rule.
// Discussion #782, Items 10c and 10d. The expected text is what tmux 3.8a
// showed for the same keys in a nested client.
//
// Registered from src/copy_mode.rs.

use super::test_copy_mode_snapshot::app_with_pane;
use super::*;
use crate::input::{send_key_to_active, send_paste_to_active, send_text_to_active};

fn copy_app(vi: bool) -> AppState {
    let mut app = app_with_pane();
    app.mode_keys = "vi".to_string();
    if vi {
        app.builtin_text_options.insert("status-keys".into(), "vi".into());
    }
    enter_copy_mode(&mut app);
    app
}

/// The text of the open copy mode prompt, with `|` for the cursor.
fn shown(app: &AppState) -> Option<String> {
    let prompt = match &app.mode {
        Mode::CopySearch { prompt, .. } | Mode::CopyGoto { prompt } => prompt,
        Mode::CopyCommandPrompt(p) => &p.prompt,
        _ => return None,
    };
    let mut chars: Vec<char> = prompt.text().chars().collect();
    chars.insert(chars.len() - prompt.back(), '|');
    Some(chars.into_iter().collect())
}

#[test]
fn status_keys_vi_has_a_command_mode_at_the_search_prompt() {
    // tmux 3.8a, `status-keys vi`, copy mode `C-s` `abc` Escape `x`:
    // `(search down) ab`, and the prompt stays open.
    let mut app = copy_app(true);
    send_text_to_active(&mut app, "/abc").unwrap();
    send_key_to_active(&mut app, "escape").unwrap();
    assert_eq!(shown(&app).as_deref(), Some("ab|c"), "Escape steps back and does not close");
    send_text_to_active(&mut app, "x").unwrap();
    assert_eq!(shown(&app).as_deref(), Some("ab|"));
    send_text_to_active(&mut app, "0iZ").unwrap();
    assert_eq!(shown(&app).as_deref(), Some("Z|ab"));
    send_key_to_active(&mut app, "escape").unwrap();
    send_text_to_active(&mut app, "q").unwrap();
    assert!(matches!(app.mode, Mode::CopyMode), "q closes in command mode");
}

#[test]
fn status_keys_vi_has_a_command_mode_at_the_goto_line_prompt() {
    // tmux 3.8a, `status-keys vi`, goto line `12` Escape `x`: `(goto line) 1`.
    let mut app = copy_app(true);
    send_text_to_active(&mut app, ":12").unwrap();
    send_key_to_active(&mut app, "escape").unwrap();
    send_text_to_active(&mut app, "x").unwrap();
    assert_eq!(shown(&app).as_deref(), Some("1|"));
}

#[test]
fn without_vi_escape_closes_the_prompt() {
    let mut app = copy_app(false);
    send_text_to_active(&mut app, "/abc").unwrap();
    send_key_to_active(&mut app, "escape").unwrap();
    assert!(matches!(app.mode, Mode::CopyMode));
}

#[test]
fn the_goto_line_prompt_remembers_what_it_was_answered_with() {
    // tmux's goto line prompt walks the command history, which psmux keeps in
    // the client; the server's prompt keeps a history of its own.
    let mut app = copy_app(false);
    send_text_to_active(&mut app, ":3").unwrap();
    send_key_to_active(&mut app, "enter").unwrap();
    send_text_to_active(&mut app, ":1").unwrap();
    send_key_to_active(&mut app, "enter").unwrap();
    send_text_to_active(&mut app, ":1").unwrap();
    send_key_to_active(&mut app, "enter").unwrap();
    assert_eq!(app.copy_goto_history, ["3", "1"], "a repeat of the newest line is not added");
    send_text_to_active(&mut app, ":").unwrap();
    send_key_to_active(&mut app, "up").unwrap();
    assert_eq!(shown(&app).as_deref(), Some("1|"));
    send_key_to_active(&mut app, "up").unwrap();
    assert_eq!(shown(&app).as_deref(), Some("3|"));
    // The search history is another list.
    assert!(app.copy_search_history.is_empty());
}

#[test]
fn a_paste_at_the_search_prompt_goes_in_at_the_cursor() {
    let mut app = copy_app(false);
    send_text_to_active(&mut app, "/lne").unwrap();
    send_key_to_active(&mut app, "left").unwrap();
    send_key_to_active(&mut app, "left").unwrap();
    send_paste_to_active(&mut app, "i").unwrap();
    assert_eq!(shown(&app).as_deref(), Some("li|ne"));
}

#[test]
fn a_line_end_in_a_paste_runs_the_search_and_the_rest_is_copy_mode_keys() {
    // tmux 3.8a: a paste is the keys it is made of, so its line end is Enter
    // and what follows reaches copy mode once the prompt has closed. Before,
    // the line end was dropped and the two lines were joined in the prompt.
    let mut app = copy_app(false);
    send_text_to_active(&mut app, "/").unwrap();
    send_paste_to_active(&mut app, "ab\n/cd").unwrap();
    assert_eq!(app.copy_search_query, "ab");
    assert_eq!(app.copy_search_history, ["ab"]);
    assert_eq!(shown(&app).as_deref(), Some("cd|"), "`/cd` opened the next search");
}

#[test]
fn a_prompt_opened_by_a_copy_mode_binding_has_vi_and_the_paste_rule() {
    let mut app = copy_app(true);
    crate::config::parse_config_line(
        &mut app,
        "bind -T copy-mode-vi Z command-prompt -T search -p 'p' \"send -X search-forward -- '%%'\"",
    );
    send_text_to_active(&mut app, "Zabc").unwrap();
    send_key_to_active(&mut app, "escape").unwrap();
    send_text_to_active(&mut app, "x").unwrap();
    assert_eq!(shown(&app).as_deref(), Some("ab|"));
    send_text_to_active(&mut app, "a").unwrap();
    send_paste_to_active(&mut app, "X\nj").unwrap();
    assert!(matches!(app.mode, Mode::CopyMode), "the line end answered the prompt");
    assert_eq!(app.copy_search_query, "abX");
    assert_eq!(app.copy_search_history, ["abX"], "a -T search prompt adds to the search history");
}
