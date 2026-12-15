// Issue #1179: tmux's config lexer (cmd-parse.y yylex_token) removes quotes
// anywhere in a word, so `bind-key -n M-'!' ...` binds M-!. psmux stripped
// quotes only around the whole key token and refused `M-'!'` with
// "unknown key". The same parse serves a config file, source-file and the
// unbind-key line. A token whose quotes do not balance keeps naming the key
// as written (a bare `"` or `'`, or `M-'`).

use super::*;
use crossterm::event::{KeyCode, KeyModifiers};

fn alt(c: char) -> (KeyCode, KeyModifiers) {
    (KeyCode::Char(c), KeyModifiers::ALT)
}
fn ch(c: char) -> (KeyCode, KeyModifiers) {
    (KeyCode::Char(c), KeyModifiers::NONE)
}

fn bound(line: &str) -> Option<(KeyCode, KeyModifiers)> {
    let mut app = crate::types::AppState::new("i1179".to_string());
    parse_config_content(&mut app, line);
    assert!(app.config_warnings.is_empty(), "{line}: {:?}", app.config_warnings);
    app.key_tables.get("root").and_then(|t| t.first()).map(|b| b.key)
}

#[test]
fn quotes_inside_the_key_word_are_removed() {
    for c in ['!', '@', '#', '$', '%', '^', '&', '*', '(', ')', '+', '<', '?', '='] {
        assert_eq!(parse_config_key_name(&format!("M-'{c}'")), Some(alt(c)), "M-'{c}'");
        assert_eq!(parse_config_key_name(&format!("M-\"{c}\"")), Some(alt(c)), "M-\"{c}\"");
    }
    assert_eq!(parse_config_key_name("'M-'C"), Some(alt('C')));
    assert_eq!(parse_config_key_name("M\"-\"x"), Some(alt('x')));
    assert_eq!(parse_config_key_name("C-'a'"), Some((KeyCode::Char('a'), KeyModifiers::CONTROL)));
    assert_eq!(parse_config_key_name("M-'Left'"), Some((KeyCode::Left, KeyModifiers::ALT)));
}

#[test]
fn the_issue_config_lines_bind_m_punctuation() {
    for (c, line) in [
        ('!', "bind-key -n M-'!' select-window -t 1"),
        ('@', "bind-key -n M-'@' select-window -t 2"),
        ('#', "bind-key -n M-'#' select-window -t 3"),
        ('$', "bind-key -n M-'$' select-window -t 4"),
        ('%', "bind-key -n M-'%' select-window -t 5"),
        ('^', "bind-key -n M-'^' select-window -t 6"),
        ('&', "bind-key -n M-'&' select-window -t 7"),
        ('*', "bind-key -n M-'*' select-window -t 8"),
        ('(', "bind-key -n M-'(' select-window -t 9"),
        (')', "bind-key -n M-')' select-window -t 10"),
    ] {
        assert_eq!(bound(line), Some(normalize_key_for_binding(alt(c))), "{line}");
    }
}

#[test]
fn whole_token_quotes_still_work() {
    assert_eq!(bound("bind-key -n 'M-!' select-window -t 1"), Some(alt('!')));
    assert_eq!(bound("bind-key -n \"M-!\" select-window -t 1"), Some(alt('!')));
    assert_eq!(bound("bind-key -n 'M-;' select-window -t 1"), Some(alt(';')));
    assert_eq!(bound(r"bind-key -n M-\; select-window -t 1"), Some(alt(';')));
    assert_eq!(bound(r"bind-key -n M-\: select-window -t 1"), Some(alt(':')));
}

#[test]
fn a_quote_as_the_key() {
    assert_eq!(bound("bind-key -n \"M-'\" select-window -t 1"), Some(alt('\'')));
    assert_eq!(bound("bind-key -n 'M-\"' select-window -t 1"), Some(alt('"')));
    assert_eq!(bound("bind-key -n M-\\\" select-window -t 1"), Some(alt('"')));
    assert_eq!(bound("bind-key -n M-\\' select-window -t 1"), Some(alt('\'')));
    // Unbalanced: taken as written, as before.
    assert_eq!(parse_config_key_name("M-'"), Some(alt('\'')));
    assert_eq!(parse_config_key_name("M-\""), Some(alt('"')));
    assert_eq!(parse_config_key_name("'"), Some(ch('\'')));
    assert_eq!(parse_config_key_name("\""), Some(ch('"')));
    assert_eq!(parse_config_key_name("'\"'"), Some(ch('"')));
    assert_eq!(parse_config_key_name("\"'\""), Some(ch('\'')));
}

#[test]
fn backslash_forms_from_1118_unchanged() {
    let ctrl_bs = (KeyCode::Char('\\'), KeyModifiers::CONTROL);
    for name in [r"C-\", r"C-\\", r#""C-\\""#, r"'C-\'"] {
        assert_eq!(parse_config_key_name(name), Some(ctrl_bs), "{name}");
    }
    assert_eq!(parse_config_key_name(r"'C-\\'"), None);
    assert_eq!(parse_config_key_name(r"\;"), Some(ch(';')));
    assert_eq!(parse_config_key_name(r"\#"), Some(ch('#')));
}

#[test]
fn empty_quotes_are_no_key() {
    assert_eq!(parse_config_key_name("''"), None);
    assert_eq!(parse_config_key_name("M-''"), None);
}

#[test]
fn unbind_takes_the_same_word() {
    let mut app = crate::types::AppState::new("i1179".to_string());
    parse_config_content(&mut app, "bind -n M-'!' new-window\nbind -n M-'@' new-window\nunbind -n M-'!'\n");
    assert!(app.config_warnings.is_empty(), "{:?}", app.config_warnings);
    let root = app.key_tables.get("root").unwrap();
    assert!(!root.iter().any(|b| b.key == alt('!')));
    assert!(root.iter().any(|b| b.key == alt('@')));
}

#[test]
fn quoted_word_in_source_file_text_is_the_same() {
    // source-file reads the file with the same parse_config_content.
    let mut app = crate::types::AppState::new("i1179".to_string());
    parse_config_content(&mut app, "bind -n M-'+' set -g @k plus\nbind -n M-\"<\" set -g @k lt\n");
    assert!(app.config_warnings.is_empty(), "{:?}", app.config_warnings);
    let root = app.key_tables.get("root").unwrap();
    assert!(root.iter().any(|b| b.key == alt('+')));
    assert!(root.iter().any(|b| b.key == alt('<')));
}
