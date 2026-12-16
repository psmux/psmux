// Ctrl key case as tmux 3.8 reads it (owner decision, round 27).
//
// tmux 3.5 and later keep the case of the key after C- (key-string.c
// key_string_lookup_string): `C-A` is 'A'|CTRL and `C-a` is 'a'|CTRL, two
// keys. Only the two character caret form folds: `^A` is C-a
// (key-string.c:283). A legacy terminal's 0x01 is C-a (tty-keys.c), so
// Ctrl+a never fires `bind C-A`. psmux's config route folded C-A into C-a
// while the CLI route kept it, so one key name meant two keys.
//
// On Windows the console reports Ctrl+Shift+a as `A` with Ctrl and Shift, and
// Ctrl+a with Caps Lock on as `A` with Ctrl alone; fold_ctrl_letter_case takes
// the case from Shift, so Ctrl+a is C-a and Ctrl+Shift+a is C-A whatever
// Caps Lock says.

use super::*;
use crossterm::event::{KeyCode, KeyModifiers};

const C: KeyModifiers = KeyModifiers::CONTROL;
const S: KeyModifiers = KeyModifiers::SHIFT;
const M: KeyModifiers = KeyModifiers::ALT;

fn ch(c: char, m: KeyModifiers) -> (KeyCode, KeyModifiers) {
    (KeyCode::Char(c), m)
}

#[test]
fn config_route_keeps_ctrl_case() {
    assert_eq!(parse_key_name("C-A"), Some(ch('A', C)));
    assert_eq!(parse_key_name("C-a"), Some(ch('a', C)));
    assert_eq!(parse_config_key_name("C-A"), Some(ch('A', C)));
    assert_eq!(parse_config_key_name("'C-A'"), Some(ch('A', C)));
    assert_eq!(parse_config_key_name("\"C-a\""), Some(ch('a', C)));
    assert_ne!(
        normalize_key_for_binding(parse_key_name("C-A").unwrap()),
        normalize_key_for_binding(parse_key_name("C-a").unwrap())
    );
}

#[test]
fn caret_form_folds_on_every_route() {
    for name in ["^A", "^a"] {
        assert_eq!(parse_key_name(name), Some(ch('a', C)), "{name}");
        assert_eq!(parse_config_key_name(name), Some(ch('a', C)), "{name}");
        assert_eq!(parse_bind_key_string(name), Some(ch('a', C)), "{name}");
    }
    // Longer caret forms are Ctrl on the rest, as in tmux.
    assert_eq!(parse_key_name("^M-a"), Some(ch('a', C | M)));
    assert_eq!(parse_key_name("^^"), Some(ch('^', C)));
}

#[test]
fn command_route_matches_config_route() {
    for name in ["C-A", "C-a", "C-S-a", "C-S-A", "M-S-y", "C-M-X", "C-M-x", "^A", "M-C", "C-Space", "C-Up", "C-\\"] {
        let cfg = parse_key_name(name).map(normalize_key_for_binding);
        let cli = parse_bind_key_string(name).map(normalize_key_for_binding);
        assert_eq!(cfg, cli, "{name}: config and command routes disagree");
    }
    assert_eq!(parse_bind_key_string("C-A"), Some(ch('A', C)));
    assert_eq!(parse_bind_key_string("C-S-y"), Some(ch('Y', C)), "was bound as C-y, fired by Ctrl+y");
    assert_eq!(parse_bind_key_string("M-S-y"), Some(ch('Y', M)));
}

#[test]
fn list_keys_prints_the_case() {
    assert_eq!(format_key_binding(&ch('A', C)), "C-A");
    assert_eq!(format_key_binding(&ch('a', C)), "C-a");
    assert_eq!(format_key_binding(&normalize_key_for_binding(parse_key_name("^A").unwrap())), "C-a");
}

#[test]
fn option_keys_keep_case_on_both_routes() {
    for route in [true, false] {
        assert_eq!(parse_option_key("C-A", route), Ok(Some(ch('A', C))), "route {route}");
        assert_eq!(parse_option_key("C-a", route), Ok(Some(ch('a', C))), "route {route}");
        assert_eq!(parse_option_key("^A", route), Ok(Some(ch('a', C))), "route {route}");
        assert_eq!(format_option_key(&parse_option_key("C-A", route).unwrap()), "C-A");
    }
}

#[test]
fn typed_ctrl_letter_takes_case_from_shift() {
    // Ctrl+b with Caps Lock on: the console reports B with Ctrl only.
    assert_eq!(fold_ctrl_letter_case(ch('B', C)), ch('b', C));
    assert_eq!(fold_ctrl_letter_case(ch('b', C)), ch('b', C));
    // Ctrl+Shift+a with or without Caps Lock.
    assert_eq!(fold_ctrl_letter_case(ch('A', C | S)), ch('A', C | S));
    assert_eq!(fold_ctrl_letter_case(ch('a', C | S)), ch('A', C | S));
    // Ctrl+Alt+a with Caps Lock on.
    assert_eq!(fold_ctrl_letter_case(ch('A', C | M)), ch('a', C | M));
    // Not a Ctrl letter: untouched.
    assert_eq!(fold_ctrl_letter_case(ch('A', S)), ch('A', S));
    assert_eq!(fold_ctrl_letter_case(ch('A', KeyModifiers::NONE)), ch('A', KeyModifiers::NONE));
    assert_eq!(fold_ctrl_letter_case(ch('[', C)), ch('[', C));
    assert_eq!(fold_ctrl_letter_case((KeyCode::Up, C)), (KeyCode::Up, C));
}

#[test]
fn typed_keys_reach_the_right_binding() {
    let typed = |k| normalize_key_for_binding(fold_ctrl_letter_case(k));
    let bound = |n: &str| normalize_key_for_binding(parse_key_name(n).unwrap());
    // Ctrl+a, also with Caps Lock on: C-a.
    assert_eq!(typed(ch('a', C)), bound("C-a"));
    assert_eq!(typed(ch('A', C)), bound("C-a"));
    assert_ne!(typed(ch('a', C)), bound("C-A"));
    // Ctrl+Shift+a: C-A.
    assert_eq!(typed(ch('A', C | S)), bound("C-A"));
    assert_ne!(typed(ch('A', C | S)), bound("C-a"));
    // Ctrl+Alt+Shift+x: C-M-X, not the plain X an AltGr fold would give.
    assert_eq!(typed(ch('X', C | M | S)), bound("C-M-X"));
    assert_eq!(typed(ch('x', C | M)), bound("C-M-x"));
}

#[cfg(windows)]
#[test]
fn altgr_fold_still_covers_punctuation() {
    // #287: AltGr+8 on a German layout is `[` with Ctrl+Alt.
    assert_eq!(normalize_key_for_binding(ch('[', C | M)), ch('[', KeyModifiers::NONE));
    assert_eq!(normalize_key_for_binding(ch('@', C | M)), ch('@', KeyModifiers::NONE));
    assert_eq!(normalize_key_for_binding(ch('X', C | M)), ch('X', C | M));
}

#[test]
fn prefix_matching() {
    let pa = parse_option_key("C-A", false).unwrap().unwrap();
    let pl = parse_option_key("C-a", false).unwrap().unwrap();
    let typed = |k| fold_ctrl_letter_case(k);
    assert!(key_is_prefix(typed(ch('A', C | S)), pa), "Ctrl+Shift+a is a C-A prefix");
    assert!(!key_is_prefix(typed(ch('a', C)), pa), "Ctrl+a is not a C-A prefix");
    assert!(!key_is_prefix(typed(ch('A', C)), pa), "Caps Lock Ctrl+a is not a C-A prefix");
    assert!(key_is_prefix(typed(ch('a', C)), pl));
    assert!(key_is_prefix(typed(ch('A', C)), pl), "Caps Lock Ctrl+a is the C-a prefix");
    assert!(!key_is_prefix(typed(ch('A', C | S)), pl));
    // The raw 0x01 of a legacy host is Ctrl+a: a C-a prefix only.
    assert_eq!(prefix_raw_control_char(pl), Some('\u{1}'));
    assert_eq!(prefix_raw_control_char(pa), None);
    assert_eq!(prefix_raw_control_char(ch('b', C)), Some('\u{2}'));
}

#[test]
fn send_keys_reads_the_caret_form_as_a_key() {
    assert_eq!(caret_key_name("^A").as_deref(), Some("C-a"));
    assert_eq!(caret_key_name("^a").as_deref(), Some("C-a"));
    assert_eq!(caret_key_name("^^").as_deref(), Some("C-^"));
    // Anything else stays text (or another key name).
    for t in ["^", "^AB", "C-A", "a^", "x"] {
        assert_eq!(caret_key_name(t), None, "{t}");
    }
}
