// Option names tmux 3.8a knows that set-option and show-options refused.
//
// TMUX_OPTION_NAMES was taken from options-table.c before tmux added
// `clear-on-attach` (4157b6475, options-table.c:312 at tag 3.8a) and the
// `after-swap-window` hook (5269e1411, OPTIONS_TABLE_AFTER_HOOK at
// options-table.c:1963). tmux accepts both names, so a tmux.conf line such
// as `set -g clear-on-attach off` failed under psmux with "invalid option".
// psmux does not implement clear-on-attach; like every other name it does
// not implement, it keeps the value as text.

use crate::server::option_catalog::{is_valid_option_name, not_an_array_error, TMUX_OPTION_NAMES};
use crate::server::options::get_option_value;

fn fresh_app() -> crate::types::AppState {
    crate::types::AppState::new("tmux_38a_option_names".to_string())
}

/// Every OPTIONS_TABLE_AFTER_HOOK entry at tag 3.8a (options-table.c:1927-1964).
const TMUX_38A_AFTER_HOOKS: &[&str] = &[
    "bind-key", "capture-pane", "copy-mode", "display-message", "display-panes",
    "kill-pane", "list-buffers", "list-clients", "list-keys", "list-panes",
    "list-sessions", "list-windows", "load-buffer", "lock-server", "new-session",
    "new-window", "paste-buffer", "pipe-pane", "refresh-client", "rename-session",
    "rename-window", "resize-pane", "resize-window", "save-buffer", "select-layout",
    "select-pane", "select-window", "send-keys", "set-buffer", "set-environment",
    "set-hook", "set-option", "show-environment", "show-messages", "show-options",
    "split-window", "swap-window", "unbind-key",
];

#[test]
fn clear_on_attach_and_after_swap_window_are_tmux_names() {
    for name in ["clear-on-attach", "after-swap-window"] {
        assert!(TMUX_OPTION_NAMES.contains(&name), "{}", name);
        assert!(is_valid_option_name(name), "{}", name);
    }
}

#[test]
fn every_tmux_38a_after_hook_is_a_valid_name() {
    for cmd in TMUX_38A_AFTER_HOOKS {
        let name = format!("after-{}", cmd);
        assert!(TMUX_OPTION_NAMES.contains(&name.as_str()), "{}", name);
    }
}

#[test]
fn set_option_validate_accepts_both_names() {
    let check = |args: &[&str]| crate::cli::parse_set_option_args(args).validate(false);
    assert!(check(&["-g", "clear-on-attach", "off"]).is_ok());
    assert!(check(&["-gu", "clear-on-attach"]).is_ok());
    assert!(check(&["-g", "after-swap-window", "display-message hi"]).is_ok());
    // A hook is an array in tmux, so an element is no "not an array" error.
    assert_eq!(not_an_array_error("after-swap-window[0]"), None);
}

#[test]
fn config_line_clear_on_attach_is_kept_without_a_warning() {
    let mut app = fresh_app();
    crate::config::parse_config_content(&mut app, "set -g clear-on-attach off\n");
    assert!(app.config_warnings.is_empty(), "{:?}", app.config_warnings);
    assert_eq!(get_option_value(&app, "clear-on-attach"), "off");
}
