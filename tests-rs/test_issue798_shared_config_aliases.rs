//! #798 r27: the shared router takes every spelling of a command it serves
//! (tmux's aliases and the psmux ones), and the startup config's commands are
//! kept only by the shared server's first session.

use super::router::{first_unsupported, is_supported, SUPPORTED};

/// tmux 3.8's `.alias` fields (cmd-*.c), full name first.
const TMUX_ALIASES: &[(&str, &str)] = &[
    ("attach-session", "attach"), ("bind-key", "bind"), ("break-pane", "breakp"),
    ("capture-pane", "capturep"), ("clear-history", "clearhist"), ("display-panes", "displayp"),
    ("confirm-before", "confirm"), ("detach-client", "detach"), ("suspend-client", "suspendc"),
    ("display-menu", "menu"), ("display-popup", "popup"), ("display-message", "display"),
    ("find-window", "findw"), ("if-shell", "if"), ("join-pane", "joinp"), ("move-pane", "movep"),
    ("kill-pane", "killp"), ("start-server", "start"), ("kill-window", "killw"),
    ("unlink-window", "unlinkw"), ("list-buffers", "lsb"), ("list-clients", "lsc"),
    ("list-commands", "lscm"), ("list-keys", "lsk"), ("list-panes", "lsp"),
    ("list-sessions", "ls"), ("list-windows", "lsw"), ("load-buffer", "loadb"),
    ("lock-server", "lock"), ("lock-session", "locks"), ("lock-client", "lockc"),
    ("move-window", "movew"), ("link-window", "linkw"), ("new-session", "new"),
    ("has-session", "has"), ("new-window", "neww"), ("paste-buffer", "pasteb"),
    ("pipe-pane", "pipep"), ("refresh-client", "refresh"), ("rename-session", "rename"),
    ("rename-window", "renamew"), ("resize-pane", "resizep"), ("resize-window", "resizew"),
    ("respawn-pane", "respawnp"), ("respawn-window", "respawnw"), ("rotate-window", "rotatew"),
    ("run-shell", "run"), ("save-buffer", "saveb"), ("show-buffer", "showb"),
    ("select-layout", "selectl"), ("next-layout", "nextl"), ("previous-layout", "prevl"),
    ("select-pane", "selectp"), ("last-pane", "lastp"), ("select-window", "selectw"),
    ("next-window", "next"), ("previous-window", "prev"), ("last-window", "last"),
    ("send-keys", "send"), ("set-buffer", "setb"), ("delete-buffer", "deleteb"),
    ("set-environment", "setenv"), ("set-option", "set"), ("set-window-option", "setw"),
    ("show-environment", "showenv"), ("show-messages", "showmsgs"), ("show-options", "show"),
    ("show-window-options", "showw"), ("show-prompt-history", "showphist"),
    ("clear-prompt-history", "clearphist"), ("source-file", "source"), ("new-pane", "newp"),
    ("split-window", "splitw"), ("swap-pane", "swapp"), ("swap-window", "swapw"),
    ("switch-client", "switchc"), ("unbind-key", "unbind"), ("wait-for", "wait"),
];

#[test]
fn singular_option_spellings_are_served() {
    // #586's singulars: the per session CLI and handler take them.
    for name in ["show-option", "show-window-option"] {
        assert!(is_supported(name), "{name} refused");
    }
    assert_eq!(first_unsupported("show-option -qvg escape-time"), None);
    assert_eq!(first_unsupported("show-window-option -gv monitor-silence ; show-option -gv @x"), None);
}

#[test]
fn psmux_extra_aliases_of_served_commands_are_served() {
    for name in ["kill-ses", "send-key", "resp"] {
        assert!(is_supported(name), "{name} refused");
    }
}

#[test]
fn every_tmux_alias_of_a_served_command_is_served() {
    for (full, alias) in TMUX_ALIASES {
        if SUPPORTED.contains(full) {
            assert!(is_supported(alias), "{alias} ({full}) refused while {full} is served");
        }
    }
}

#[test]
fn commands_the_shared_server_refuses_stay_refused_under_every_name() {
    for name in ["link-window", "linkw", "unlink-window", "unlinkw", "attach-session", "attach", "a", "at", "lock-server", "lock"] {
        assert!(!is_supported(name), "{name} served");
    }
    assert_eq!(first_unsupported("show-option -gv x ; linkw -s a:1").as_deref(), Some("linkw"));
    assert!(!is_supported("no-such-command"));
}

#[test]
fn config_warnings_request_reaches_the_session() {
    assert!(is_supported("__config-warnings"));
}

#[test]
fn startup_config_keeps_commands_only_inside_the_shared_server() {
    // A unit test process is no shared server: the startup config is read
    // exactly as on master (config::parse_startup_config's shared arm never
    // asks), so the per session path is untouched.
    assert!(!super::startup_config_keeps_commands());
}
