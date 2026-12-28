// The prompt every prompt shares (crate::prompt::Prompt): its editing keys,
// `status-keys vi`, the history, Tab, a paste, and what of it is drawn. The
// results of the keys are those of tmux 3.8 at the same prompt of
// choose-tree -w, choose-tree -s and choose-buffer, and at the
// `command-prompt -I'#W'` prompt tmux renames a window with.

use super::*;

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SEPARATORS: &str = "-./";

fn search_prompt() -> Prompt {
    Prompt::new(PromptSpec { label: "(search) ", limit: Some(256), ..Default::default() })
}

/// One key, with `vi` for `status-keys vi` and `history` for the history the
/// prompt walks. A C-y with nothing cut pastes "BUF".
fn key_with(p: &mut Prompt, code: KeyCode, mods: KeyModifiers, vi: bool, history: Option<&mut Vec<String>>) -> KeyResult {
    p.key(code, mods, &mut PromptEnv {
        status_keys_vi: vi,
        separators: SEPARATORS,
        history,
        top_buffer: &mut || Some("BUF".to_string()),
        aliases: &mut || vec!["zzalias".to_string()],
    })
}

fn key(p: &mut Prompt, code: KeyCode, mods: KeyModifiers, vi: bool) -> KeyResult {
    key_with(p, code, mods, vi, None)
}

fn paste<'a>(p: &mut Prompt, data: &'a str, history: Option<&mut Vec<String>>) -> (KeyResult, &'a str) {
    p.paste(data, &mut PromptEnv {
        status_keys_vi: false,
        separators: SEPARATORS,
        history,
        top_buffer: &mut || None,
        aliases: &mut || Vec::new(),
    })
}

fn typed(text: &str) -> Prompt {
    let mut p = search_prompt();
    for c in text.chars() {
        assert_eq!(key(&mut p, KeyCode::Char(c), NONE, false), KeyResult::Handled);
    }
    p
}

/// The text with `|` for the cursor, after `keys` at the end of `text`.
fn after(text: &str, keys: &[(KeyCode, KeyModifiers)]) -> String {
    let mut p = typed(text);
    for &(code, mods) in keys {
        assert_eq!(key(&mut p, code, mods, false), KeyResult::Handled);
    }
    shown(&p)
}

fn shown(p: &Prompt) -> String {
    let mut chars: Vec<char> = p.text().chars().collect();
    chars.insert(chars.len() - p.back(), '|');
    chars.into_iter().collect()
}

#[test]
fn the_editing_keys_of_the_command_prompt_work() {
    use KeyCode::*;
    let x = (Char('X'), KeyModifiers::SHIFT);
    let path = "ls /usr/local";
    for (text, keys, want) in [
        ("abc", vec![x], "abcX|"),
        ("abc", vec![(Left, NONE), x], "abX|c"),
        ("abc", vec![(Home, NONE), x], "X|abc"),
        ("abc", vec![(Home, NONE), (End, NONE), x], "abcX|"),
        ("abc", vec![(Home, NONE), (Right, NONE), x], "aX|bc"),
        ("abc", vec![(Home, NONE), (Delete, NONE)], "|bc"),
        ("abc", vec![(Left, NONE), (Backspace, NONE)], "a|c"),
        ("abc", vec![(Char('a'), CTRL), x], "X|abc"),
        ("abc", vec![(Char('a'), CTRL), (Char('e'), CTRL), x], "abcX|"),
        ("abc", vec![(Char('b'), CTRL), (Char('b'), CTRL), x], "aX|bc"),
        ("abc", vec![(Char('a'), CTRL), (Char('f'), CTRL), x], "aX|bc"),
        ("abc", vec![(Char('a'), CTRL), (Char('d'), CTRL)], "|bc"),
        ("abc", vec![(Char('h'), CTRL)], "ab|"),
        ("abc", vec![(Char('b'), CTRL), (Char('k'), CTRL)], "ab|"),
        ("abc", vec![(Char('u'), CTRL), x], "X|"),
        ("abc", vec![(Char('t'), CTRL)], "acb|"),
        (path, vec![(Char('b'), ALT), x], "ls /usr/X|local"),
        (path, vec![(Char('a'), CTRL), (Char('f'), ALT), x], "lsX| /usr/local"),
        (path, vec![(Left, CTRL), x], "ls /usr/X|local"),
        (path, vec![(Char('a'), CTRL), (Right, CTRL), x], "lsX| /usr/local"),
        (path, vec![(Char('w'), CTRL)], "ls /usr/|"),
        (path, vec![(Char('w'), CTRL), (Char('a'), CTRL), (Char('y'), CTRL)], "local|ls /usr/"),
        ("abc", vec![(Char('b'), CTRL), (Char('y'), CTRL)], "abBUF|c"),
        ("abc", vec![(Char('x'), ALT), x], "abcX|"),
        // No history and not the command type: Up and Tab change nothing.
        ("abc", vec![(Up, NONE), (Tab, NONE), x], "abcX|"),
        ("日本", vec![(Left, NONE), x], "日X|本"),
        // AltGr arrives as Ctrl+Alt: `@` on a German layout is a character.
        ("a", vec![(Char('@'), CTRL | ALT)], "a@|"),
    ] {
        assert_eq!(after(text, &keys), want, "{text} {keys:?}");
    }
}

#[test]
fn a_prompt_opens_on_its_text_with_the_cursor_at_the_end() {
    let mut p = Prompt::new(PromptSpec { label: "name: ", initial: "win", limit: None, completes: true });
    assert_eq!(shown(&p), "win|");
    assert_eq!(p.window(30), ("name: win".into(), 9));
    key(&mut p, KeyCode::Char('2'), NONE, false);
    assert_eq!(key(&mut p, KeyCode::Enter, NONE, false), KeyResult::Accepted("win2".into()));
}

#[test]
fn enter_gives_the_text_and_tmux_s_cancel_keys_drop_it() {
    assert_eq!(key(&mut typed("logs"), KeyCode::Enter, NONE, false), KeyResult::Accepted("logs".into()));
    assert_eq!(key(&mut typed(""), KeyCode::Enter, NONE, false), KeyResult::Accepted(String::new()));
    assert_eq!(key(&mut typed("a"), KeyCode::Esc, NONE, false), KeyResult::Closed);
    for c in ['c', 'g', '['] {
        assert_eq!(key(&mut typed("a"), KeyCode::Char(c), CTRL, false), KeyResult::Closed, "C-{c}");
    }
}

#[test]
fn status_keys_vi_has_a_command_mode() {
    let run = |text: &str, keys: &str| {
        let mut p = typed(text);
        assert_eq!(key(&mut p, KeyCode::Esc, NONE, true), KeyResult::Handled);
        assert!(p.vi_command(), "Escape enters command mode and does not close");
        let mut last = KeyResult::Handled;
        for c in keys.chars() {
            last = key(&mut p, KeyCode::Char(c), NONE, true);
        }
        (shown(&p), last)
    };
    assert_eq!(run("abc", "0iX"), ("X|abc".into(), KeyResult::Handled));
    assert_eq!(run("ab cd", "bx"), ("ab |d".into(), KeyResult::Handled));
    // tmux 3.8a, `status-keys vi`, `abc` Escape `x` at a prompt: `ab`.
    assert_eq!(run("abc", "x"), ("ab|".into(), KeyResult::Handled));
    assert_eq!(run("abc", "q").1, KeyResult::Closed);
    // Enter still accepts in command mode.
    let mut p = typed("abc");
    key(&mut p, KeyCode::Esc, NONE, true);
    assert_eq!(key(&mut p, KeyCode::Enter, NONE, true), KeyResult::Accepted("abc".into()));
}

#[test]
fn up_and_down_walk_the_history_the_opener_gives() {
    let mut history = vec!["one".to_string(), "two".to_string()];
    let mut p = typed("x");
    let mut walk = |p: &mut Prompt, code| {
        key_with(p, code, NONE, false, Some(&mut history));
        shown(p)
    };
    assert_eq!(walk(&mut p, KeyCode::Up), "two|");
    assert_eq!(walk(&mut p, KeyCode::Up), "one|");
    assert_eq!(walk(&mut p, KeyCode::Up), "one|", "the oldest stays");
    assert_eq!(walk(&mut p, KeyCode::Down), "two|");
    assert_eq!(walk(&mut p, KeyCode::Down), "|", "past the newest is an empty line");
    // C-p and C-n are Up and Down.
    let mut p = typed("");
    assert_eq!(key_with(&mut p, KeyCode::Char('p'), CTRL, false, Some(&mut history)), KeyResult::Handled);
    assert_eq!(shown(&p), "two|");
}

#[test]
fn enter_adds_to_the_history_as_tmux_does() {
    let mut history = vec!["one".to_string()];
    key_with(&mut typed("two"), KeyCode::Enter, NONE, false, Some(&mut history));
    // Not a repeat of the newest entry, and not an empty line
    // (prompt_add_history, prompt-history.c:173 at tag 3.8a).
    key_with(&mut typed("two"), KeyCode::Enter, NONE, false, Some(&mut history));
    key_with(&mut typed(""), KeyCode::Enter, NONE, false, Some(&mut history));
    assert_eq!(history, ["one", "two"]);
    // A cancelled prompt adds nothing.
    key_with(&mut typed("three"), KeyCode::Esc, NONE, false, Some(&mut history));
    assert_eq!(history, ["one", "two"]);
}

#[test]
fn enter_adds_the_line_as_typed() {
    // tmux adds the buffer itself, leading spaces and all (prompt.c:1446 at
    // tag 3.8a); `:  set -g @t c` then Up reads `:  set -g @t c`.
    let mut history = Vec::new();
    let got = key_with(&mut typed("  a b"), KeyCode::Enter, NONE, false, Some(&mut history));
    assert_eq!(got, KeyResult::Accepted("  a b".into()));
    assert_eq!(history, ["  a b"]);
}

#[test]
fn the_next_prompt_of_dash_p_keeps_what_c_w_cut() {
    // tmux 3.8a, `command-prompt -p one:,two:`: `abc` C-w Enter, then C-y
    // at the second prompt reads `two: abc` (prompt_update, prompt.c:278).
    let mut p = typed("abc");
    key(&mut p, KeyCode::Char('w'), CTRL, false);
    assert_eq!(key(&mut p, KeyCode::Enter, NONE, false), KeyResult::Accepted(String::new()));
    p.update("x");
    assert_eq!(shown(&p), "x|", "the next prompt opens on its own text");
    key(&mut p, KeyCode::Char('y'), CTRL, false);
    assert_eq!(shown(&p), "xabc|");
    // vi command mode carries over too, and the history walk starts again.
    let mut history = vec!["one".to_string(), "two".to_string()];
    let mut p = typed("a");
    key_with(&mut p, KeyCode::Up, NONE, false, Some(&mut history));
    key(&mut p, KeyCode::Esc, NONE, true);
    p.update("");
    assert!(p.vi_command());
    key(&mut p, KeyCode::Char('i'), NONE, true);
    key_with(&mut p, KeyCode::Up, NONE, false, Some(&mut history));
    assert_eq!(shown(&p), "two|");
}

#[test]
fn tab_completes_only_at_a_prompt_of_the_command_type() {
    let command = || Prompt::new(PromptSpec { label: "name: ", completes: true, ..Default::default() });
    let mut p = command();
    paste(&mut p, "new-w", None);
    key(&mut p, KeyCode::Tab, NONE, false);
    assert_eq!(shown(&p), "new-window |");
    // Several names: they are shown after the cursor until the next key.
    let mut p = command();
    paste(&mut p, "zz", None);
    p.key(KeyCode::Tab, NONE, &mut PromptEnv {
        status_keys_vi: false,
        separators: "",
        history: None,
        top_buffer: &mut || None,
        aliases: &mut || vec!["zzfoo".to_string(), "zzbar".to_string()],
    });
    assert_eq!(p.matches(), Some(&["zzbar".to_string(), "zzfoo".to_string()][..]));
    key(&mut p, KeyCode::Left, NONE, false);
    assert_eq!(p.matches(), None, "any key drops them");
    // A search prompt has no completion.
    let mut p = typed("new-w");
    key(&mut p, KeyCode::Tab, NONE, false);
    assert_eq!(shown(&p), "new-w|");
}

#[test]
fn a_paste_goes_in_at_the_cursor_and_its_line_end_is_enter() {
    let mut p = typed("[]");
    key(&mut p, KeyCode::Left, NONE, false);
    assert_eq!(paste(&mut p, "one  two", None), (KeyResult::Handled, ""));
    assert_eq!(shown(&p), "[one  two|]");
    // tmux 3.8a: pasting `ab<newline>cd` at a prompt accepts `ab`, and `cd`
    // goes where keys go once the prompt is closed.
    let mut history = Vec::new();
    let mut p = typed("");
    assert_eq!(paste(&mut p, "ab\r\ncd", Some(&mut history)), (KeyResult::Accepted("ab".into()), "cd"));
    assert_eq!(history, ["ab"]);
    assert_eq!(paste(&mut typed("x"), "\n", None), (KeyResult::Accepted("x".into()), ""));
    assert_eq!(paste(&mut typed(""), "a\rb\nc", None), (KeyResult::Accepted("a".into()), "b\nc"));
    // Any other control character is a key with no use here, so a pasted Tab
    // neither ends the paste nor goes in.
    let mut p = typed("");
    assert_eq!(paste(&mut p, "a\tb", None), (KeyResult::Handled, ""));
    assert_eq!(shown(&p), "ab|");
}

#[test]
fn the_text_has_a_limit_and_no_half_character() {
    let mut p = typed("a");
    paste(&mut p, &"日".repeat(200), None);
    assert_eq!(p.text().chars().count(), 1 + 85);
    key(&mut p, KeyCode::Char('語'), NONE, false);
    assert_eq!(p.text().chars().count(), 1 + 85);
    // No limit at the rename overlay.
    let mut p = Prompt::new(PromptSpec { label: "name: ", ..Default::default() });
    paste(&mut p, &"a".repeat(1000), None);
    assert_eq!(p.text().len(), 1000);
}

#[test]
fn the_cursor_stays_in_the_columns_there_are() {
    assert_eq!(typed("logs").window(30), ("(search) logs".into(), 13));
    assert_eq!(typed("日本").window(30), ("(search) 日本".into(), 13));
    let mut p = typed("abcdefghijklmnopqrstuvwxyz");
    let (text, col) = p.window(19);
    assert_eq!((text.as_str(), col), ("(search) rstuvwxyz", 18));
    key(&mut p, KeyCode::Home, NONE, false);
    assert_eq!(p.window(19), ("(search) abcdefghij".into(), 9));
    assert_eq!(p.window(4).1, 9);
}
