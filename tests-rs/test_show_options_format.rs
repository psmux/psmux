// `show-options -F format` (tmux 3.8, cmd-show-options.c:185-258).
//
// THE ORACLE: every expected line below was printed by tmux 3.8 (7f2a35ad)
// under WSL for the same commands with the format ALL, unless the comment
// beside it names a value psmux has its own default for.

use super::*;
use crate::config::parse_config_line;
use crate::types::{LayoutKind, Node};

/// Every variable show-options fills in (tmux.1, FORMATS).
const ALL: &str = "#{option_name}|#{option_array_key}|#{option_has_array_key}|#{option_has_value}|#{option_is_array}|#{option_is_hook}|#{option_is_parent}|#{option_is_string}|#{option_is_user}|#{option_value_only}|#{option_value}";

/// A session with one window, which is what makes a line without `-g` the
/// session's own.
fn running(lines: &[&str]) -> AppState {
    let mut app = AppState::new("showformat".to_string());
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
    for line in lines {
        parse_config_line(&mut app, line);
    }
    app
}

/// The reply to `show-options <flags> -F <format> [name]`.
fn show_with(app: &AppState, format: &str, flags: &[&str], name: &[&str]) -> String {
    let args: Vec<&str> = flags.iter().chain(&["-F", format]).chain(name).copied().collect();
    render(app, &ShowRequest::parse("show-options", &args).unwrap())
}

fn show(app: &AppState, flags: &[&str], name: &str) -> String {
    show_with(app, ALL, flags, &[name])
}

#[test]
fn a_user_option_fills_every_variable_in_each_table() {
    let app = running(&[
        "set -g @g 'G \"q\" v'", "set @s S", "set -s @v V", "set -w @w W", "set -gw @gw GW", "set -g @empty ''",
    ]);
    assert_eq!(show(&app, &["-g"], "@g"), "@g||0|1|0|0|0|1|1|0|G \"q\" v\n");
    assert_eq!(show(&app, &[], "@s"), "@s||0|1|0|0|0|1|1|0|S\n");
    assert_eq!(show(&app, &["-s"], "@v"), "@v||0|1|0|0|0|1|1|0|V\n");
    assert_eq!(show(&app, &["-w"], "@w"), "@w||0|1|0|0|0|1|1|0|W\n");
    assert_eq!(show(&app, &["-gw"], "@gw"), "@gw||0|1|0|0|0|1|1|0|GW\n");
    assert_eq!(show(&app, &["-g"], "@empty"), "@empty||0|1|0|0|0|1|1|0|\n");
    assert_eq!(show(&app, &["-A"], "@g"), "@g||0|1|0|0|1|1|1|0|G \"q\" v\n");
    assert_eq!(show(&app, &["-wA"], "@gw"), "@gw||0|1|0|0|1|1|1|0|GW\n");
    assert_eq!(show(&app, &["-gv"], "@g"), "@g||0|1|0|0|0|1|1|1|G \"q\" v\n");
    assert_eq!(show(&app, &["-g"], "@g[0]"), "@g|0|1|1|0|0|0|1|1|0|G \"q\" v\n");
    assert_eq!(show(&app, &[], "@g"), "ERROR: invalid option: @g\n");
    assert_eq!(show(&app, &["-q"], "@g"), "");
}

#[test]
fn a_table_option_says_whether_it_is_a_string() {
    let app = running(&[]);
    for (name, string) in [
        ("status", 0), ("status-left", 1), ("mouse", 0), ("prefix", 0), ("history-limit", 0),
        ("status-style", 1), ("status-bg", 0), ("status-justify", 0), ("default-size", 1),
        ("word-separators", 1), ("cursor-colour", 1), ("mode-keys", 0), ("escape-time", 0),
        ("pane-border-status", 0), ("popup-style", 1), ("status-keys", 0),
    ] {
        let shown = show_with(&app, "#{option_name} #{option_is_string}#{option_is_user}#{option_is_array}", &["-g"], &[name]);
        assert_eq!(shown, format!("{} {}00\n", name, string));
    }
    // An element of an option that is no array reads the option, its key kept.
    assert_eq!(
        show_with(&app, "#{option_name}|#{option_array_key}|#{option_has_array_key}|#{option_is_array}", &["-g"], &["status-left[0]"]),
        "status-left|0|1|0\n"
    );
}

#[test]
fn an_array_prints_a_line_per_element() {
    let app = running(&["set -s command-alias[x] 'zz=list-keys'"]);
    let aliases = show(&app, &["-s"], "command-alias");
    assert!(aliases.starts_with("command-alias|0|1|1|1|0|0|1|0|0|split-pane=split-window\n"), "{aliases}");
    assert!(aliases.ends_with("command-alias|x|1|1|1|0|0|1|0|0|zz=list-keys\n"), "{aliases}");

    let environment = show(&app, &["-g"], "update-environment");
    assert!(environment.starts_with(
        "update-environment|0|1|1|1|0|0|1|0|0|DISPLAY\nupdate-environment|1|1|1|1|0|0|1|0|0|KRB5CCNAME\n"
    ), "{environment}");
    assert_eq!(show(&app, &["-g"], "update-environment[1]"), "update-environment|1|1|1|1|0|0|1|0|0|KRB5CCNAME\n");
    assert_eq!(show(&app, &["-g"], "update-environment[99]"), "update-environment|99|1|1|1|0|0|1|0|0|\n");
    assert_eq!(show(&app, &["-A"], "update-environment[1]"), "update-environment|1|1|1|1|0|1|1|0|0|KRB5CCNAME\n");
}

#[test]
fn an_empty_array_prints_one_line_without_a_value_even_with_v() {
    let app = running(&[]);
    assert_eq!(show(&app, &["-s"], "user-keys"), "user-keys||0|0|1|0|0|1|0|0|\n");
    assert_eq!(show(&app, &["-sv"], "user-keys"), "user-keys||0|0|1|0|0|1|0|1|\n");
    assert_eq!(show(&app, &["-gw"], "pane-colours"), "pane-colours||0|0|1|0|0|0|0|0|\n");
    assert_eq!(show(&app, &["-g"], "pane-colors"), "pane-colours||0|0|1|0|0|0|0|0|\n");
    // The window holds none of its own.
    assert_eq!(show(&app, &["-w"], "pane-colours"), "");
}

#[test]
fn a_hook_is_an_array_marked_as_a_hook() {
    let mut app = running(&[]);
    assert_eq!(show(&app, &["-g"], "after-new-window"), "after-new-window||0|0|1|1|0|0|0|0|\n");
    app.hooks.insert("after-new-window".into(), vec!["display-message x".into(), "list-keys".into()]);
    assert_eq!(
        show(&app, &["-g"], "after-new-window"),
        "after-new-window|0|1|1|1|1|0|0|0|0|display-message x\nafter-new-window|1|1|1|1|1|0|0|0|0|list-keys\n"
    );
}

#[test]
fn inherited_is_marked_with_capital_a_only() {
    let app = running(&["set -g status-left L", "set status-right R", "set -w monitor-activity on"]);
    assert_eq!(show(&app, &["-A"], "status-left"), "status-left||0|1|0|0|1|1|0|0|L\n");
    assert_eq!(show(&app, &["-g"], "status-left"), "status-left||0|1|0|0|0|1|0|0|L\n");
    assert_eq!(show(&app, &["-A"], "status-right"), "status-right||0|1|0|0|0|1|0|0|R\n");
    assert_eq!(show(&app, &["-wA"], "monitor-activity"), "monitor-activity||0|1|0|0|0|0|0|0|on\n");
    assert_eq!(show(&app, &["-gw"], "mode-keys"), "mode-keys||0|1|0|0|0|0|0|0|emacs\n");
    assert_eq!(show(&app, &["-wA"], "remain-on-exit"), "remain-on-exit||0|1|0|0|1|0|0|0|off\n");
    // Not the pane's, not the session's own: nothing without -A.
    assert_eq!(show(&app, &["-p"], "status-left"), "");
    assert_eq!(show(&app, &["-pA"], "status-left"), "status-left||0|1|0|0|1|1|0|0|L\n");
    assert_eq!(show(&app, &["-p"], "status-right"), "status-right||0|1|0|0|0|1|0|0|R\n");
}

#[test]
fn a_named_window_query_reads_the_windows_own_table() {
    let app = running(&["set -w monitor-activity on", "set -g status-left L"]);
    assert_eq!(show(&app, &["-w"], "monitor-activity"), "monitor-activity||0|1|0|0|0|0|0|0|on\n");
    // Not the window's own: nothing without -A, as `show -w` without -F.
    assert_eq!(show(&app, &["-w"], "remain-on-exit"), "");
    assert_eq!(show(&app, &["-w"], "status-left"), "");
    assert_eq!(show(&app, &["-wA"], "remain-on-exit"), "remain-on-exit||0|1|0|0|1|0|0|0|off\n");
    assert_eq!(show(&app, &["-wA"], "status-left"), "status-left||0|1|0|0|1|1|0|0|L\n");
    assert_eq!(show(&app, &["-wA"], "pane-base-index"), "pane-base-index||0|1|0|0|1|0|0|0|0\n");
    // psmux: libtmux reads pane-base-index with `show -wv` (#321), so it
    // answers without -A too, unmarked. tmux 3.8 prints nothing here.
    assert_eq!(show(&app, &["-w"], "pane-base-index"), "pane-base-index||0|1|0|0|0|0|0|0|0\n");
    let app = running(&["set -w pane-base-index 1"]);
    assert_eq!(show(&app, &["-w"], "pane-base-index"), "pane-base-index||0|1|0|0|0|0|0|0|1\n");
}

#[test]
fn a_listing_prints_the_options_of_the_table_asked_for() {
    let app = running(&["set -g @g G", "set @s S", "set -s @v V", "set -w @w W", "set -gw @gw GW", "set -w remain-on-exit on"]);
    let names = |flags: &[&str]| -> Vec<String> {
        let args: Vec<&str> = flags.iter().chain(&["-F", "#{option_name}"]).copied().collect();
        let mut request = ShowRequest::parse("show-options", &args).unwrap();
        if request.lists_session() {
            request.listing = "status-left \"[#S]\nmouse trap\" \nmouse on\nupdate-environment[0] A\nupdate-environment[1] B\n@g G\n".to_string();
        }
        let mut names: Vec<String> = render(&app, &request).lines().map(str::to_string).collect();
        names.dedup();
        names
    };
    assert_eq!(names(&["-w"]), ["remain-on-exit", "@w"]);
    assert_eq!(names(&["-g"]), ["status-left", "mouse", "update-environment", "@g"]);
    assert_eq!(names(&[]), ["status-left", "mouse", "update-environment", "@s"]);
    let server = names(&["-s"]);
    assert!(server.contains(&"escape-time".to_string()) && server.contains(&"@v".to_string()), "{server:?}");
    assert!(!server.contains(&"status-left".to_string()) && !server.contains(&"@g".to_string()), "{server:?}");
    let window = names(&["-gw"]);
    assert!(window.contains(&"remain-on-exit".to_string()) && window.contains(&"@gw".to_string()), "{window:?}");
    assert!(!window.contains(&"@w".to_string()), "{window:?}");
}

#[test]
fn the_format_is_a_whole_format() {
    let app = running(&["set -g @g 'G \"q\" v'", "set -g status-left '[#S] '"]);
    let one = |format: &str, name: &str| show_with(&app, format, &["-g"], &[name]);
    assert_eq!(one("", "status"), "\n");
    assert_eq!(one("lit", "status"), "lit\n");
    // No strftime pass: format_expand, not format_expand_time.
    assert_eq!(one("%H %% #{window_name} #{session_name}", "status"), "%H %% w0 showformat\n");
    assert_eq!(one("#{?option_is_string,str,other}", "status-left"), "str\n");
    assert_eq!(one("#{?option_is_string,str,other}", "status"), "other\n");
    assert_eq!(one("#{?#{m:@*,#{option_name}},yes,no}", "@g"), "yes\n");
    assert_eq!(one("#{q:option_value}", "@g"), "G\\ \\\"q\\\"\\ v\n");
    assert_eq!(one("#{=3:option_value}", "@g"), "G \"\n");
    assert_eq!(one("#{E:option_value}", "status-left"), "[showformat] \n");
    // Outside show-options they are empty.
    assert_eq!(crate::format::expand_format("#{option_name}|#{option_is_string}|", &app), "||");
}

#[test]
fn a_value_with_a_newline_stays_one_entry() {
    let mut app = running(&[]);
    app.global_session_user_options.insert("@nl".into(), "a\nmouse b".into());
    assert_eq!(show_with(&app, "<#{option_name}=#{option_value}>", &["-g"], &[]), "<@nl=a\nmouse b>\n");
}

#[test]
fn the_flags_are_read_before_and_after_the_name() {
    let parse = |args: &[&str]| ShowRequest::parse("show-options", args);
    assert_eq!(parse(&["-g", "status"]).unwrap().template, None);
    assert_eq!(parse(&["-g", "--", "-F"]).unwrap().name.as_deref(), Some("-F"));
    for args in [&["-g", "-F", "x", "status"][..], &["-gF", "x", "status"], &["-gFx", "status"], &["-F", "a", "-gF", "x", "--", "status"], &["status", "-g", "-F", "x"]] {
        let request = parse(args).unwrap();
        assert_eq!((request.template.as_deref(), request.name.as_deref(), request.global), (Some("x"), Some("status"), true), "{args:?}");
        assert!(!request.window && !request.values_only);
    }
    // A format that looks like flags is not read as flags.
    let request = parse(&["-F", "-wvs", "-t", "a:1", "@x"]).unwrap();
    assert_eq!((request.template.as_deref(), request.target.as_str()), (Some("-wvs"), "a:1"));
    assert!(!request.window && !request.values_only && !request.server);
    assert!(ShowRequest::parse("showw", &["-F", "x"]).unwrap().window);
}

#[test]
fn an_unknown_name_is_refused_unless_quiet() {
    let app = running(&[]);
    assert_eq!(show(&app, &["-g"], "nosuch"), "ERROR: invalid option: nosuch\n");
    assert_eq!(show(&app, &["-gq"], "nosuch"), "");
}

#[test]
fn every_tmux_option_has_the_type_tmux_gives_it() {
    // `show -s|-g|-gw -F '#{option_name} #{option_is_string}'` on tmux 3.8,
    // the options that are strings. Any other name of its table is not.
    const STRINGS: &[&str] = &[
        "automatic-rename-format", "clock-mode-colour", "codepoint-widths",
        "command-alias", "copy-command", "copy-mode-current-line-number-style",
        "copy-mode-current-line-style", "copy-mode-current-match-style",
        "copy-mode-line-number-style", "copy-mode-mark-style",
        "copy-mode-match-style", "copy-mode-position-format",
        "copy-mode-position-style", "copy-mode-selection-style",
        "cursor-colour", "dark-theme-black", "dark-theme-blue",
        "dark-theme-cyan", "dark-theme-dark-grey", "dark-theme-green",
        "dark-theme-light-grey", "dark-theme-magenta", "dark-theme-red",
        "dark-theme-white", "dark-theme-yellow", "default-command",
        "default-shell", "default-size", "default-terminal",
        "display-panes-active-colour", "display-panes-border-style",
        "display-panes-colour", "display-panes-format", "editor",
        "fill-character", "history-file", "key-table", "light-theme-black",
        "light-theme-blue", "light-theme-cyan", "light-theme-dark-grey",
        "light-theme-green", "light-theme-light-grey", "light-theme-magenta",
        "light-theme-red", "light-theme-white", "light-theme-yellow",
        "lock-command", "main-pane-height", "main-pane-width",
        "menu-border-style", "menu-selected-style", "menu-style",
        "message-command-style", "message-format", "message-style",
        "mode-style", "other-pane-height", "other-pane-width",
        "pane-active-border-style", "pane-border-format", "pane-border-style",
        "pane-scrollbars-style", "pane-status-current-style",
        "pane-status-style", "popup-border-style", "popup-style",
        "prompt-command-cursor-colour", "prompt-cursor-colour",
        "remain-on-exit-format", "session-status-current-style",
        "session-status-style", "set-titles-string", "status-format",
        "status-left", "status-left-style", "status-right",
        "status-right-style", "status-style", "switch-mode-match-style",
        "terminal-features", "terminal-overrides", "tree-mode-border-style",
        "tree-mode-preview-format", "tree-mode-preview-style",
        "tree-mode-selection-style", "update-environment", "user-keys",
        "window-active-style", "window-pane-current-status-format",
        "window-pane-status-format", "window-status-activity-style",
        "window-status-bell-style", "window-status-current-format",
        "window-status-current-style", "window-status-format",
        "window-status-last-style", "window-status-separator",
        "window-status-style", "window-style", "word-separators",
    ];
    for name in option_catalog::TMUX_OPTION_NAMES {
        // The other spellings tmux maps to a name of the table (options_other_names).
        let table_name = if name.ends_with("-color") || *name == "pane-colors" {
            name.replace("-color", "-colour")
        } else {
            name.to_string()
        };
        assert_eq!(is_string_option(&table_name), STRINGS.contains(&table_name.as_str()), "{name}");
    }
}

/// The errors of args_parse (arguments.c), for every route.
#[test]
fn a_wrong_command_line_is_refused() {
    let parse = |args: &[&str]| ShowRequest::parse("show-options", args).map(|_| ());
    assert_eq!(parse(&["-Z"]), Err("unknown flag -Z".to_string()));
    assert_eq!(parse(&["-gqZ", "status"]), Err("unknown flag -Z".to_string()));
    assert_eq!(parse(&["-g", "-F"]), Err("-F expects an argument".to_string()));
    assert_eq!(parse(&["-gt"]), Err("-t expects an argument".to_string()));
    let too_many = Err("too many arguments (need at most 1)".to_string());
    assert_eq!(parse(&["-g", "status", "mouse"]), too_many);
    assert_eq!(parse(&["status", "--", "mouse"]), too_many);
    assert_eq!(parse(&["-v", "status", "-t", "s"]), Ok(()), "flags after the name");
    assert!(is_quiet("show", &["-gq", "nosuch"]));
    assert!(!is_quiet("show", &["-q", "-Z"]), "-q does not hide a wrong flag");
    assert!(!is_quiet("list-windows", &["-q"]));
}

fn plain(app: &AppState, args: &[&str]) -> String {
    render(app, &ShowRequest::parse("show-options", args).unwrap())
}

/// `-H` adds the hooks of the scope to a listing (cmd_show_options_all).
#[test]
fn capital_h_lists_the_hooks_too() {
    let app = running(&[
        "set-hook -g after-new-window 'display-message a'",
        "set-hook -ga after-new-window 'display-message b'",
        "set-hook -gw window-resized 'display-message w'",
        "set -w @w W",
    ]);
    assert_eq!(
        plain(&app, &["-H"]),
        "after-new-window[0] display-message a\nafter-new-window[1] display-message b\n"
    );
    assert_eq!(plain(&app, &["-Hv"]), "display-message a\ndisplay-message b\n");
    assert_eq!(plain(&app, &["-wH"]), "@w W\nwindow-resized[0] display-message w\n");
    let global = plain(&app, &["-gH"]);
    assert!(global.starts_with("after-bind-key\nafter-capture-pane\n"), "{global}");
    assert!(global.contains("\nafter-new-window[1] display-message b\nafter-paste-buffer\n"));
    assert!(!global.contains("window-resized"));
    let inherited = plain(&app, &["-AH"]);
    assert!(inherited.starts_with("after-bind-key*\n") && inherited.contains("\nafter-new-window[0] display-message a\n"));
    assert!(!plain(&app, &["-gHv"]).contains("after-"), "an empty hook has no value to print");
    assert!(!plain(&app, &["-sH"]).contains("display-message"), "no hook is a server option");
    assert_eq!(
        plain(&app, &["-wH", "-F", "#{option_name}|#{option_is_hook}"]),
        "@w|0\nwindow-resized|1\n"
    );
}

/// A hook is an option, so its name works without -H.
#[test]
fn a_hook_is_shown_by_name() {
    let app = running(&["set-hook -g after-new-window 'display-message a'"]);
    assert_eq!(plain(&app, &["-g", "after-new-window"]), "after-new-window[0] display-message a\n");
    assert_eq!(plain(&app, &["-gv", "after-new-window[0]"]), "display-message a\n");
    assert_eq!(plain(&app, &["-g", "after-kill-pane"]), "after-kill-pane\n");
    assert_eq!(plain(&app, &["after-kill-pane"]), "", "an empty hook is a global option");
}
