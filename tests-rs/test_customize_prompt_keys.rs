// customize-mode: what the client makes of a key or a paste while one of the
// prompts over the list is open.

use super::{customize_paste_line, customize_prompt_key, customize_prompt_now, CustomizeKey::*};
use crate::types::CustomizePrompt::{Search, Value};
use crossterm::event::{KeyCode, KeyModifiers};
use std::time::{Duration, Instant};

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;

#[test]
fn characters_are_text_and_keys_have_names() {
    assert_eq!(customize_prompt_key(KeyCode::Char('d'), NONE), Text('d'));
    assert_eq!(customize_prompt_key(KeyCode::Char('A'), KeyModifiers::SHIFT), Text('A'));
    assert_eq!(customize_prompt_key(KeyCode::Char(' '), NONE), Text(' '));
    // AltGr arrives as Ctrl+Alt: `@` on a German layout is a character.
    assert_eq!(customize_prompt_key(KeyCode::Char('@'), CTRL | ALT), Text('@'));
    for (code, mods, name) in [
        (KeyCode::Char('a'), CTRL, "C-a"),
        (KeyCode::Char('b'), ALT, "M-b"),
        (KeyCode::Left, CTRL, "C-Left"),
        (KeyCode::Left, KeyModifiers::SHIFT, "Left"),
        (KeyCode::Backspace, NONE, "BSpace"),
        (KeyCode::Delete, NONE, "DC"),
        (KeyCode::Home, NONE, "Home"),
    ] {
        assert_eq!(customize_prompt_key(code, mods), Key(name.to_string()));
    }
}

#[test]
fn every_name_sent_is_one_word_the_editor_knows_or_ignores() {
    // `C-;` would end the line it is sent in.
    assert_eq!(customize_prompt_key(KeyCode::Char(';'), CTRL), Nothing);
    assert_eq!(customize_prompt_key(KeyCode::Char('"'), ALT), Nothing);
    assert_eq!(customize_prompt_key(KeyCode::Null, NONE), Nothing);
}

#[test]
fn enter_and_the_closing_keys_go_to_the_server_s_prompt_too() {
    // The prompt decides what they do: under `status-keys vi`, Escape enters
    // command mode instead of closing.
    assert_eq!(customize_prompt_key(KeyCode::Enter, NONE), Key("Enter".into()));
    assert_eq!(customize_prompt_key(KeyCode::Esc, NONE), Key("Escape".into()));
    assert_eq!(customize_prompt_key(KeyCode::Char('['), CTRL), Key("Escape".into()));
    assert_eq!(customize_prompt_key(KeyCode::Char('c'), CTRL), Key("C-c".into()));
    assert_eq!(customize_prompt_key(KeyCode::Char('g'), CTRL), Key("C-g".into()));
    assert_eq!(customize_prompt_key(KeyCode::Char('c'), NONE), Text('c'));
}

#[test]
fn a_prompt_just_asked_for_takes_the_keys_before_a_frame_shows_it() {
    let now = Instant::now();
    assert_eq!(customize_prompt_now(None, None), None);
    assert_eq!(customize_prompt_now(None, Some((Value, now))), Some(Value));
    assert_eq!(customize_prompt_now(Some(Search), Some((Value, now))), Some(Search));
    if let Some(old) = now.checked_sub(Duration::from_secs(1)) {
        assert_eq!(customize_prompt_now(None, Some((Value, old))), None);
    }
}

#[test]
fn a_paste_goes_to_the_prompt_or_nowhere() {
    assert_eq!(customize_paste_line("a ; b", Some(Value)).unwrap(), "customize-edit-paste YSA7IGI=\n");
    assert_eq!(customize_paste_line("a ; b", None), None);
}
