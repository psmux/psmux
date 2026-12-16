// Issue #1178: `bind-key -n M-C ...` in a config file was bound as M-c. The
// config key parser lowercased the character after every modifier, so
// Alt+Shift+C never fired and a later `M-c` (or `M-h` after `M-H`) replaced
// the earlier binding. tmux keeps the case after the modifiers
// (key-string.c key_string_lookup_string): M-C is Alt+Shift+C (ESC C) and M-c
// is Alt+c (ESC c). Ctrl keeps the case too, as tmux 3.8 does: C-A is not C-a.

use super::*;
use crossterm::event::{KeyCode, KeyModifiers};

const ALT: KeyModifiers = KeyModifiers::ALT;

fn alt(c: char) -> (KeyCode, KeyModifiers) {
    (KeyCode::Char(c), ALT)
}

fn root_bindings(content: &str) -> Vec<((KeyCode, KeyModifiers), String)> {
    let mut app = crate::types::AppState::new("i1178".to_string());
    parse_config_content(&mut app, content);
    assert!(app.config_warnings.is_empty(), "{content}: {:?}", app.config_warnings);
    app.key_tables
        .get("root")
        .map(|t| {
            t.iter()
                .map(|b| (b.key, crate::commands::format_action(&b.action)))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn alt_keeps_the_case_of_the_key() {
    assert_eq!(parse_key_name("M-C"), Some(alt('C')));
    assert_eq!(parse_key_name("M-c"), Some(alt('c')));
    assert_ne!(parse_key_name("M-C"), parse_key_name("M-c"));
    assert_eq!(parse_config_key_name("M-H"), Some(alt('H')));
    assert_eq!(parse_config_key_name("'M-J'"), Some(alt('J')));
    assert_eq!(parse_config_key_name("\"M-L\""), Some(alt('L')));
}

#[test]
fn alt_shift_spellings_name_the_same_key() {
    // M-S-c, S-M-c and M-C are all Alt+Shift+C.
    for name in ["M-S-c", "S-M-c", "M-C", "M-S-C"] {
        assert_eq!(parse_key_name(name), Some(alt('C')), "{name}");
    }
}

#[test]
fn ctrl_keeps_case_as_tmux_38() {
    // tmux 3.5 and later: C-A is 'A'|CTRL, a key of its own; only the two
    // character caret form folds (key-string.c:283).
    let ctrl = KeyModifiers::CONTROL;
    assert_eq!(parse_key_name("C-A"), Some((KeyCode::Char('A'), ctrl)));
    assert_eq!(parse_key_name("C-a"), Some((KeyCode::Char('a'), ctrl)));
    assert_eq!(parse_key_name("C-M-X"), Some((KeyCode::Char('X'), ctrl | ALT)));
    assert_eq!(parse_key_name("^A"), Some((KeyCode::Char('a'), ctrl)));
    // S- still names the shifted character.
    assert_eq!(parse_key_name("S-a"), Some((KeyCode::Char('A'), KeyModifiers::NONE)));
}

#[test]
fn named_keys_with_alt_are_unchanged() {
    assert_eq!(parse_key_name("M-Left"), Some((KeyCode::Left, ALT)));
    assert_eq!(parse_key_name("M-left"), Some((KeyCode::Left, ALT)));
    assert_eq!(parse_key_name("M-Enter"), Some((KeyCode::Enter, ALT)));
    assert_eq!(parse_key_name("M-1"), Some(alt('1')));
}

#[test]
fn non_ascii_alt_keeps_case_too() {
    assert_eq!(parse_key_name("M-Ф"), Some(alt('Ф')));
    assert_eq!(parse_key_name("M-ф"), Some(alt('ф')));
}

#[test]
fn config_keeps_upper_and_lower_alt_bindings_apart() {
    let content = "\
bind-key -n M-C new-window
bind-key -n M-H split-window -v
bind-key -n M-J split-window -h
bind-key -n M-h select-pane -L
bind-key -n M-j select-pane -D
bind-key -n M-L last-window
bind-key -n M-l select-pane -R
bind-key -n M-c kill-pane
";
    let b = root_bindings(content);
    let find = |k| b.iter().find(|(key, _)| *key == k).map(|(_, c)| c.clone());
    assert_eq!(b.len(), 8, "{b:?}");
    assert_eq!(find(alt('C')).as_deref(), Some("new-window"));
    assert_eq!(find(alt('c')).as_deref(), Some("kill-pane"));
    assert_eq!(find(alt('H')).as_deref(), Some("split-window -v"));
    assert_eq!(find(alt('h')).as_deref(), Some("select-pane -L"));
    assert_eq!(find(alt('J')).as_deref(), Some("split-window -h"));
    assert_eq!(find(alt('j')).as_deref(), Some("select-pane -D"));
    assert_eq!(find(alt('L')).as_deref(), Some("last-window"));
    assert_eq!(find(alt('l')).as_deref(), Some("select-pane -R"));
}

#[test]
fn pressed_alt_shift_c_matches_the_m_upper_c_binding() {
    // crossterm reports Alt+Shift+C as Char('C') with ALT|SHIFT; binding
    // lookup drops SHIFT from a character, so it meets the M-C binding and
    // not the M-c one.
    let pressed = normalize_key_for_binding((KeyCode::Char('C'), ALT | KeyModifiers::SHIFT));
    let bound_upper = normalize_key_for_binding(parse_config_key_name("M-C").unwrap());
    let bound_lower = normalize_key_for_binding(parse_config_key_name("M-c").unwrap());
    assert_eq!(pressed, bound_upper);
    assert_ne!(pressed, bound_lower);
    let pressed_lower = normalize_key_for_binding((KeyCode::Char('c'), ALT));
    assert_eq!(pressed_lower, bound_lower);
}

#[test]
fn list_keys_prints_the_case_back() {
    assert_eq!(format_key_binding(&alt('C')), "M-C");
    assert_eq!(format_key_binding(&alt('c')), "M-c");
}

#[test]
fn unbind_m_upper_leaves_m_lower() {
    let mut app = crate::types::AppState::new("i1178".to_string());
    parse_config_content(&mut app, "bind -n M-C new-window\nbind -n M-c kill-pane\nunbind -n M-C\n");
    assert!(app.config_warnings.is_empty(), "{:?}", app.config_warnings);
    let root = app.key_tables.get("root").unwrap();
    assert!(root.iter().any(|b| b.key == alt('c')));
    assert!(!root.iter().any(|b| b.key == alt('C')));
}
