// The `(search) ` prompt the choosers share: its editing keys, a paste, and
// what of it is drawn. The results of the keys are those of tmux 3.8 at the
// same prompt of choose-tree -w, choose-tree -s and choose-buffer.

use super::*;

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SEPARATORS: &str = "-./";

fn key(p: &mut SearchPrompt, code: KeyCode, mods: KeyModifiers, vi: bool) -> Outcome {
    p.key(code, mods, vi, SEPARATORS, || Some("BUF".to_string()))
}

fn typed(text: &str) -> SearchPrompt {
    let mut p = SearchPrompt::default();
    for c in text.chars() {
        assert_eq!(key(&mut p, KeyCode::Char(c), NONE, false), Outcome::Open);
    }
    p
}

/// The text with `|` for the cursor, after `keys` at the end of `text`.
fn after(text: &str, keys: &[(KeyCode, KeyModifiers)]) -> String {
    let mut p = typed(text);
    for &(code, mods) in keys {
        assert_eq!(key(&mut p, code, mods, false), Outcome::Open);
    }
    shown(&p)
}

fn shown(p: &SearchPrompt) -> String {
    let mut chars: Vec<char> = p.text.chars().collect();
    chars.insert(chars.len() - p.back, '|');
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
        ("abc", vec![(Up, NONE), (Tab, NONE), x], "abcX|"),
        ("日本", vec![(Left, NONE), x], "日X|本"),
        // AltGr arrives as Ctrl+Alt: `@` on a German layout is a character.
        ("a", vec![(Char('@'), CTRL | ALT)], "a@|"),
    ] {
        assert_eq!(after(text, &keys), want, "{text} {keys:?}");
    }
}

#[test]
fn enter_gives_the_text_and_tmux_s_cancel_keys_drop_it() {
    assert_eq!(key(&mut typed("logs"), KeyCode::Enter, NONE, false), Outcome::Search("logs".into()));
    assert_eq!(key(&mut typed(""), KeyCode::Enter, NONE, false), Outcome::Search(String::new()));
    assert_eq!(key(&mut typed("a"), KeyCode::Esc, NONE, false), Outcome::Cancelled);
    for c in ['c', 'g', '['] {
        assert_eq!(key(&mut typed("a"), KeyCode::Char(c), CTRL, false), Outcome::Cancelled, "C-{c}");
    }
}

#[test]
fn status_keys_vi_has_a_command_mode() {
    let run = |text: &str, keys: &str| {
        let mut p = typed(text);
        assert_eq!(key(&mut p, KeyCode::Esc, NONE, true), Outcome::Open);
        let mut last = Outcome::Open;
        for c in keys.chars() {
            last = key(&mut p, KeyCode::Char(c), NONE, true);
        }
        (shown(&p), last)
    };
    assert_eq!(run("abc", "0iX"), ("X|abc".into(), Outcome::Open));
    assert_eq!(run("ab cd", "bx"), ("ab |d".into(), Outcome::Open));
    assert_eq!(run("abc", "q").1, Outcome::Cancelled);
}

#[test]
fn a_paste_is_its_first_line_at_the_cursor() {
    let mut p = typed("[]");
    key(&mut p, KeyCode::Left, NONE, false);
    p.paste("one  two\r\nthree");
    assert_eq!(shown(&p), "[one  two|]");
    p.paste("\n");
    assert_eq!(shown(&p), "[one  two|]");
}

#[test]
fn the_text_has_a_limit_and_no_half_character() {
    let mut p = typed("a");
    p.paste(&"日".repeat(200));
    assert_eq!(p.text.chars().count(), 1 + 85);
    key(&mut p, KeyCode::Char('語'), NONE, false);
    assert_eq!(p.text.chars().count(), 1 + 85);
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
