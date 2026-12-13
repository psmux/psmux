// display-menu reads its definition with the quote-aware command line
// parser, as tmux's argument parser does, so a quoted title, item name or
// command keeps its spaces. Splitting at every space broke
// `"Left / right 50/50"` into several fields.

use super::*;

#[test]
fn quoted_menu_fields_keep_their_spaces() {
    let menu = parse_menu_definition(
        r#"-T "New window" "1: Split (R 25%)" 1 "new-window; split-window -h" "" "2: Plain" 2 new-window"#,
        None,
        None,
    );
    assert_eq!(menu.title, "New window");
    assert_eq!(menu.items.len(), 3);
    assert_eq!(menu.items[0].name, "1: Split (R 25%)");
    assert_eq!(menu.items[0].key, Some('1'));
    assert_eq!(menu.items[0].command, "new-window; split-window -h");
    assert!(menu.items[1].is_separator);
    assert_eq!(menu.items[2].name, "2: Plain");
    assert_eq!(menu.items[2].key, Some('2'));
    assert_eq!(menu.items[2].command, "new-window");
}

#[test]
fn display_menu_command_opens_a_menu_with_quoted_fields() {
    let mut app = AppState::new("menu_quoted".to_string());
    execute_command_string(&mut app, r#"display-menu -T "Pick one" "Left / right 50/50" l "split-window -h""#).unwrap();
    let Mode::MenuMode { menu } = &app.mode else { panic!("menu did not open") };
    assert_eq!(menu.title, "Pick one");
    assert_eq!(menu.items.len(), 1);
    assert_eq!(menu.items[0].name, "Left / right 50/50");
    assert_eq!(menu.items[0].command, "split-window -h");
}

#[test]
fn unquoted_menu_fields_are_unchanged() {
    let menu = parse_menu_definition("-T Layouts Even e select-layout", None, None);
    assert_eq!(menu.title, "Layouts");
    assert_eq!(menu.items.len(), 1);
    assert_eq!(menu.items[0].name, "Even");
    assert_eq!(menu.items[0].key, Some('e'));
    assert_eq!(menu.items[0].command, "select-layout");
}
