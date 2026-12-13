// Issue #1153: `set -s @a`, `set -g @a` and `set @a` wrote one table, so the
// last of them replaced the other two and `set -u` in any of the three
// cleared all of them.
//
// THE ORACLE (tmux 3.8 under WSL, 7f2a35ad, one session):
//
//     set -g @a G; set @a S        show -gv @a -> G     show -v @a -> S
//     set -s @a V                  show -sv @a -> V     #{@a} -> V
//     set -u @a                    show -gv @a -> G     show -sv @a -> V
//     set -g @c G; set -a @c +S    show -v @c -> +S     show -gv @c -> G
//     set -g @o G; set -o @o X     rc 0, show -v @o -> X
//     set -go @o Y                 already set: @o, rc 1
//     set -so @o Z                 rc 0, show -sv @o -> Z
//
// format_find reads the server, pane, window, global window, session and
// global session tables in that order (format.c:4624-4634).

use super::*;
use crate::config::parse_config_line;
use crate::types::{AppState, LayoutKind, Node};

/// A session with one window, which is what makes a line without `-g` the
/// session's own (a startup config has no window yet).
fn running() -> AppState {
    let mut app = AppState::new("issue1153".to_string());
    app.windows.push(crate::types::Window {
        root: Node::Split { kind: LayoutKind::Horizontal, sizes: vec![], children: vec![] },
        active_path: vec![],
        name: "w0".to_string(),
        id: 0,
        area: ratatui::layout::Rect::new(0, 0, 80, 24),
        window_size: None,
        window_options: Default::default(),
        activity_flag: false,
        bell_flag: false,
        silence_flag: false,
        last_output_time: std::time::Instant::now(),
        last_seen_version: 0,
        manual_rename: false,
        layout_index: 0,
        pane_mru: vec![],
        zoom_saved: None,
        linked_from: None,
        floating: Vec::new(),
        floating_focus: None,
    });
    app.window_indices.push(0);
    app
}

fn run(app: &mut AppState, lines: &[&str]) {
    for line in lines {
        parse_config_line(app, line);
    }
}

/// What the server, the global session and the session table hold.
fn tables<'a>(app: &'a AppState, name: &str) -> [Option<&'a str>; 3] {
    [UserOptionScope::Server, UserOptionScope::GlobalSession, UserOptionScope::Session]
        .map(|scope| user_option_store(app, scope).get(name).map(String::as_str))
}

fn fmt(app: &AppState, name: &str) -> String {
    crate::format::expand_format_for_window(&format!("#{{{}}}", name), app, 0)
}

#[test]
fn the_flags_pick_the_table() {
    use UserOptionScope::*;
    for (flags, window_command, expected) in [
        ("", false, Some(Session)),
        ("q", false, Some(Session)),
        ("g", false, Some(GlobalSession)),
        ("s", false, Some(Server)),
        ("sg", false, Some(Server)),
        ("sw", false, Some(Server)),
        ("sp", false, Some(Server)),
        ("s", true, Some(Server)),
        ("w", false, None),
        ("gw", false, None),
        ("p", false, None),
        ("", true, None),
        ("g", true, None),
    ] {
        assert_eq!(user_option_scope(flags, window_command), expected, "-{flags} setw={window_command}");
    }
}

#[test]
fn each_scope_keeps_its_own_value() {
    let mut app = running();
    run(&mut app, &["set -s @a V", "set -g @a G", "set @a S"]);
    assert_eq!(tables(&app, "@a"), [Some("V"), Some("G"), Some("S")]);
    // Any order.
    let mut app = running();
    run(&mut app, &["set @a S", "set -g @a G", "set -s @a V"]);
    assert_eq!(tables(&app, "@a"), [Some("V"), Some("G"), Some("S")]);
}

#[test]
fn unset_clears_one_table_only() {
    let mut app = running();
    run(&mut app, &["set -s @a V", "set -g @a G", "set @a S"]);
    run(&mut app, &["set -u @a"]);
    assert_eq!(tables(&app, "@a"), [Some("V"), Some("G"), None]);
    run(&mut app, &["set -gu @a"]);
    assert_eq!(tables(&app, "@a"), [Some("V"), None, None]);
    run(&mut app, &["set -sU @a"]);
    assert_eq!(tables(&app, "@a"), [None, None, None]);
}

#[test]
fn append_reads_the_target_table_not_the_inherited_value() {
    let mut app = running();
    run(&mut app, &["set -g @c G", "set -a @c +S", "set -sa @c V"]);
    assert_eq!(tables(&app, "@c"), [Some("V"), Some("G"), Some("+S")]);
    run(&mut app, &["set -ga @c 2", "set -a @c 2", "set -sa @c 2"]);
    assert_eq!(tables(&app, "@c"), [Some("V2"), Some("G2"), Some("+S2")]);
}

#[test]
fn only_if_unset_asks_the_target_table() {
    let mut app = running();
    run(&mut app, &["set -g @o G", "set -o @o X", "set -so @o Z"]);
    assert_eq!(tables(&app, "@o"), [Some("Z"), Some("G"), Some("X")]);
    assert!(app.config_warnings.is_empty(), "{:?}", app.config_warnings);
    run(&mut app, &["set -go @o no", "set -o @o no", "set -so @o no"]);
    assert_eq!(tables(&app, "@o"), [Some("Z"), Some("G"), Some("X")]);
    assert_eq!(app.config_warnings.iter().filter(|w| w.contains("already set: @o")).count(), 3);
}

#[test]
fn a_format_reads_the_tables_in_tmux_order() {
    let mut app = running();
    let mut expected = "G";
    assert_eq!(fmt(&app, "@a"), "");
    for line in ["set -g @a G", "set @a S", "set -gw @a GW", "set -w @a W", "set -s @a V"] {
        run(&mut app, &[line]);
        expected = line.rsplit(' ').next().unwrap_or(expected);
        assert_eq!(fmt(&app, "@a"), expected, "after {line}");
    }
    // A plugin's `#{name}` without the `@` reads the same chain.
    run(&mut app, &["set -g @cpu_probe G", "set -s @cpu_probe V"]);
    assert_eq!(fmt(&app, "cpu_probe"), "V");
}

#[test]
fn a_startup_config_line_without_g_is_global() {
    // No window yet: the #803 rule for a built in session option.
    let mut app = AppState::new("issue1153".to_string());
    run(&mut app, &["set @cfg N", "set -s @cs V", "set -g @cg G"]);
    assert_eq!(tables(&app, "@cfg"), [None, Some("N"), None]);
    assert_eq!(tables(&app, "@cs"), [Some("V"), None, None]);
    assert_eq!(tables(&app, "@cg"), [None, Some("G"), None]);
}

#[test]
fn server_scope_wins_over_the_window_flag() {
    let mut app = running();
    run(&mut app, &["set -sgw @a V", "setw -s @b V"]);
    assert_eq!(tables(&app, "@a"), [Some("V"), None, None]);
    assert_eq!(tables(&app, "@b"), [Some("V"), None, None]);
    assert!(app.global_window_user_options.is_empty());
    assert!(app.windows[0].window_options.is_empty());
}

#[test]
fn show_reads_the_table_asked_for() {
    let mut app = running();
    run(&mut app, &["set -g @g G", "set @s S", "set -s @v V"]);
    let look = |name: &str, table| lookup_user_option(&app, name, "", table).map(|(value, _)| value);
    for (table, g, s, v) in [
        (UserOptionTable::Server, None, None, Some("V")),
        (UserOptionTable::GlobalSession, Some("G"), None, None),
    ] {
        assert_eq!(look("@g", table).as_deref(), g, "{table:?}");
        assert_eq!(look("@s", table).as_deref(), s, "{table:?}");
        assert_eq!(look("@v", table).as_deref(), v, "{table:?}");
    }
    // `-A` alone looks at the parent, and no table's parent is the server's.
    for (inherited, global) in [(false, None), (true, Some(("G".to_string(), true)))] {
        let table = UserOptionTable::Session { inherited };
        assert_eq!(lookup_user_option(&app, "@s", "", table), Some(("S".into(), false)));
        assert_eq!(lookup_user_option(&app, "@g", "", table), global);
        assert_eq!(lookup_user_option(&app, "@v", "", table), None);
    }
}

#[test]
fn a_listing_prints_one_table_sorted() {
    let mut app = running();
    run(&mut app, &["set -g @b G", "set -g @a G", "set -s @v 'V V'", "set -s @e ''", "set @o S"]);
    let list = |table, values| render_user_option_listing(&app, table, values);
    assert_eq!(list(UserOptionTable::GlobalSession, false), "@a \"G\"\n@b \"G\"\n");
    assert_eq!(list(UserOptionTable::Session { inherited: false }, false), "@o \"S\"\n");
    assert_eq!(list(UserOptionTable::Server, false), "@e ''\n@v \"V V\"\n");
    assert_eq!(list(UserOptionTable::Server, true), "\nV V\n");
}

#[test]
fn psmux_own_names_follow_the_chain() {
    let mut app = running();
    assert!(app.kill_descendants_on_exit());
    run(&mut app, &["set -g @kill-descendants off"]);
    assert!(!app.kill_descendants_on_exit());
    run(&mut app, &["set @kill-descendants on"]);
    assert!(app.kill_descendants_on_exit(), "the session's own value wins");
    run(&mut app, &["set -s @kill-descendants off"]);
    assert!(!app.kill_descendants_on_exit(), "the server value is read first");
}
