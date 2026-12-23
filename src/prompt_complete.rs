//! Tab at a command prompt completes a word, as tmux 3.8a does (prompt.c,
//! `prompt_replace_complete` at :996 to :1060 and `prompt_complete` at
//! :1690 to :1727, tag 3.8a).
//!
//! The first word of the line completes from the command table and the
//! names `command-alias` defines. Any other word completes from those, the
//! names in tmux's options table and the layout names
//! (`prompt_complete_commands`, prompt.c:1558 to :1613). One match goes in
//! with a space after it. Several matches put in the longest prefix they
//! share, and when that adds nothing the matches are kept for the prompt to
//! show after the cursor (`prompt_store_complete`, prompt.c:1666 to :1682;
//! drawn by `prompt_draw_complete`, prompt.c:368 to :396). Any key drops
//! them again (prompt.c:1224 to :1229), so the next Tab works them out
//! afresh.
//!
//! tmux does this at a prompt of the `command` type only, which every
//! `command-prompt` without `-T` is (prompt.c:1695). The shared prompt
//! editor calls this for Tab (`copy_mode::prompt_edit_completing`) when the
//! prompt it edits says it is of that type.

/// What a Tab did to the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabResult {
    /// Nothing to complete: not the first word, an empty word, or no match.
    Nothing,
    /// The word was replaced: by the one match and a space, or by the longer
    /// prefix every match shares.
    Replaced,
    /// Several matches and nothing more to put in: these are shown.
    Matches(Vec<String>),
}

/// The longest word tmux completes, in bytes: it copies the word into a
/// 64 byte buffer and gives up on one that does not fit with its NUL
/// (prompt.c:1026 to :1032).
const WORD_MAX: usize = 63;

/// Every name in tmux 3.8a's options table, the hooks included: the `.name`
/// entries and the OPTIONS_TABLE_*HOOK entries of options-table.c at tag
/// 3.8a, which `prompt_complete_commands` walks (prompt.c:1604). The other
/// spellings tmux also accepts (`cursor-color` for `cursor-colour`,
/// `options_other_names`) are not in that table and do not complete. This is
/// tmux's list, not psmux's: a name psmux does not implement still
/// completes, as it would in tmux.
pub const TMUX_OPTION_TABLE: &[&str] = &[
    "activity-action", "after-bind-key", "after-capture-pane",
    "after-copy-mode", "after-display-message", "after-display-panes",
    "after-kill-pane", "after-list-buffers", "after-list-clients",
    "after-list-keys", "after-list-panes", "after-list-sessions",
    "after-list-windows", "after-load-buffer", "after-lock-server",
    "after-new-session", "after-new-window", "after-paste-buffer",
    "after-pipe-pane", "after-refresh-client", "after-rename-session",
    "after-rename-window", "after-resize-pane", "after-resize-window",
    "after-save-buffer", "after-select-layout", "after-select-pane",
    "after-select-window", "after-send-keys", "after-set-buffer",
    "after-set-environment", "after-set-hook", "after-set-option",
    "after-show-environment", "after-show-messages", "after-show-options",
    "after-split-window", "after-swap-window", "after-unbind-key",
    "aggressive-resize", "alert-activity", "alert-bell", "alert-silence",
    "allow-passthrough", "allow-rename", "allow-set-title", "alternate-screen",
    "assume-paste-time", "automatic-rename", "automatic-rename-format",
    "backspace", "base-index", "bell-action", "buffer-limit", "clear-on-attach",
    "client-active", "client-attached", "client-closed", "client-created",
    "client-dark-theme", "client-detached", "client-focus-in",
    "client-focus-out", "client-light-theme", "client-resized",
    "client-session-changed", "clock-mode-colour", "clock-mode-style",
    "codepoint-widths", "command-alias", "command-error", "copy-command",
    "copy-mode-current-line-number-style", "copy-mode-current-line-style",
    "copy-mode-current-match-style", "copy-mode-line-number-style",
    "copy-mode-line-numbers", "copy-mode-mark-style", "copy-mode-match-style",
    "copy-mode-position-format", "copy-mode-position-style",
    "copy-mode-selection-style", "cursor-colour", "cursor-style",
    "dark-theme-black", "dark-theme-blue", "dark-theme-cyan",
    "dark-theme-dark-grey", "dark-theme-green", "dark-theme-light-grey",
    "dark-theme-magenta", "dark-theme-red", "dark-theme-white",
    "dark-theme-yellow", "default-client-command", "default-command",
    "default-shell", "default-size", "default-terminal", "destroy-unattached",
    "detach-on-destroy", "display-panes-active-colour",
    "display-panes-border-style", "display-panes-colour",
    "display-panes-format", "display-panes-time", "display-time", "editor",
    "escape-time", "exit-empty", "exit-unattached", "extended-keys",
    "extended-keys-format", "fill-character", "focus-events",
    "focus-follows-mouse", "get-clipboard", "history-file", "history-limit",
    "initial-repeat-time", "input-buffer-size", "key-table",
    "light-theme-black", "light-theme-blue", "light-theme-cyan",
    "light-theme-dark-grey", "light-theme-green", "light-theme-light-grey",
    "light-theme-magenta", "light-theme-red", "light-theme-white",
    "light-theme-yellow", "lock-after-time", "lock-command", "main-pane-height",
    "main-pane-width", "marked-pane-changed", "menu-border-lines",
    "menu-border-style", "menu-selected-style", "menu-style",
    "message-command-style", "message-format", "message-limit", "message-line",
    "message-style", "mode-keys", "mode-style", "monitor-activity",
    "monitor-bell", "monitor-silence", "mouse", "other-pane-height",
    "other-pane-width", "pane-active-border-style", "pane-activity",
    "pane-base-index", "pane-bell", "pane-border-format",
    "pane-border-indicators", "pane-border-lines", "pane-border-status",
    "pane-border-style", "pane-colours", "pane-command-finished",
    "pane-command-started", "pane-created", "pane-died", "pane-exited",
    "pane-focus-in", "pane-focus-out", "pane-mode-changed", "pane-mode-entered",
    "pane-mode-exited", "pane-moved", "pane-prompt-closed",
    "pane-prompt-opened", "pane-resized", "pane-scrollbars",
    "pane-scrollbars-position", "pane-scrollbars-style",
    "pane-scrollbars-timeout", "pane-set-clipboard", "pane-shell-prompt",
    "pane-status-current-style", "pane-status-style", "pane-title-changed",
    "popup-border-lines", "popup-border-style", "popup-style", "prefix",
    "prefix-timeout", "prefix2", "prompt-command-cursor-colour",
    "prompt-command-cursor-style", "prompt-cursor-colour",
    "prompt-cursor-style", "prompt-history-limit", "remain-on-exit",
    "remain-on-exit-format", "renumber-windows", "repeat-time",
    "scroll-on-clear", "session-added-to-group", "session-closed",
    "session-created", "session-removed-from-group", "session-renamed",
    "session-status-current-style", "session-status-style",
    "session-window-changed", "set-clipboard", "set-titles",
    "set-titles-string", "silence-action", "status", "status-bg", "status-fg",
    "status-format", "status-interval", "status-justify", "status-keys",
    "status-left", "status-left-length", "status-left-style", "status-position",
    "status-right", "status-right-length", "status-right-style", "status-style",
    "switch-mode-match-style", "synchronize-panes", "terminal-features",
    "terminal-overrides", "theme", "tiled-layout-max-columns",
    "tree-mode-border-style", "tree-mode-preview-format",
    "tree-mode-preview-style", "tree-mode-selection-style",
    "update-environment", "user-keys", "variation-selector-always-wide",
    "visual-activity", "visual-bell", "visual-silence", "window-active-style",
    "window-closed", "window-created", "window-layout-changed", "window-linked",
    "window-pane-changed", "window-pane-current-status-format",
    "window-pane-status-format", "window-renamed", "window-resized",
    "window-size", "window-status-activity-style", "window-status-bell-style",
    "window-status-current-format", "window-status-current-style",
    "window-status-format", "window-status-last-style",
    "window-status-separator", "window-status-style", "window-style",
    "window-unlinked", "window-unzoomed", "window-zoomed", "word-separators",
    "wrap-search", "xterm-keys",
];

/// The layout names tmux 3.8a completes (prompt.c:1567 to :1576 at tag
/// 3.8a).
pub const LAYOUT_NAMES: &[&str] = &[
    "even-horizontal",
    "even-vertical",
    "main-horizontal",
    "main-horizontal-mirrored",
    "main-vertical",
    "main-vertical-mirrored",
    "tiled",
];

/// The names of `command-alias` elements, each `name=command`. An element
/// without `=` gives no name (prompt.c:1588).
pub fn alias_names<'a>(values: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    values
        .into_iter()
        .filter_map(|value| value.split_once('=').map(|(name, _)| name.to_string()))
        .collect()
}

/// The names that start with `word`, each once, sorted the way tmux's
/// `qsort` with `strcmp` sorts them: the command names and the alias names,
/// and for a word that is not the first of the line (`at_start` false) the
/// option names and the layout names too (prompt.c:1602 to :1611).
pub fn command_matches(word: &str, aliases: &[String], at_start: bool) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    let others: &[&[&str]] = if at_start { &[] } else { &[TMUX_OPTION_TABLE, LAYOUT_NAMES] };
    let names = crate::list_commands::COMMAND_TABLE
        .iter()
        .map(|(name, _, _)| *name)
        .chain(aliases.iter().map(String::as_str))
        .chain(others.iter().flat_map(|names| names.iter().copied()));
    for name in names {
        if name.starts_with(word) && !list.iter().any(|seen| seen == name) {
            list.push(name.to_string());
        }
    }
    list.sort();
    list
}

/// The longest prefix every entry shares, cut at a character boundary.
/// tmux compares bytes (prompt.c:1617 to :1634); a cut inside a character
/// cannot happen for its own names, only for an alias name, and a
/// Rust string cannot hold half a character.
fn common_prefix(list: &[String]) -> String {
    let Some((first, rest)) = list.split_first() else {
        return String::new();
    };
    let mut end = first.len();
    for other in rest {
        end = first
            .char_indices()
            .zip(other.chars())
            .take_while(|((_, a), b)| a == b)
            .last()
            .map_or(0, |((i, a), _)| i + a.len_utf8())
            .min(end);
    }
    first[..end].to_string()
}

/// Tab at a command prompt whose line is `input` and whose cursor sits
/// `back` characters before the end, the way the shared prompt editor counts
/// (`copy_mode::prompt_edit`). `aliases` gives the `command-alias` names,
/// and is only called when there is a word to complete, because the client
/// has to ask the server for them.
///
/// The word is the one around the character before the cursor, out to the
/// spaces on either side, so it can go on past the cursor; the replacement
/// takes all of it and leaves the cursor after what went in
/// (prompt.c:1003 to :1023 and :1043 to :1057).
pub fn complete(input: &mut String, back: &mut usize, aliases: impl FnOnce() -> Vec<String>) -> TabResult {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let idx = len - (*back).min(len);
    let space = |at: usize| at < len && chars[at] == ' ';

    let at = idx.saturating_sub(1);
    let mut first = at;
    while first > 0 && !space(first) {
        first -= 1;
    }
    while first < len && space(first) {
        first += 1;
    }
    let mut last = at;
    while last < len && !space(last) {
        last += 1;
    }
    while last > 0 && space(last) {
        last -= 1;
    }
    if last < len {
        last += 1;
    }
    // tmux passes the word's offset, and only a word at offset 0 is the
    // command name (prompt.c:1698): after a leading space it is not.
    if last <= first {
        return TabResult::Nothing;
    }
    let at_start = first == 0;
    let word: String = chars[first..last].iter().collect();
    if word.len() > WORD_MAX {
        return TabResult::Nothing;
    }

    let list = command_matches(&word, &aliases(), at_start);
    let out = match list.as_slice() {
        [] => return TabResult::Nothing,
        [only] => format!("{} ", only),
        _ => common_prefix(&list),
    };
    if out == word {
        return TabResult::Matches(list);
    }

    let mut rebuilt: String = chars[..first].iter().collect();
    rebuilt.push_str(&out);
    let after: String = chars[last..].iter().collect();
    *back = after.chars().count();
    rebuilt.push_str(&after);
    *input = rebuilt;
    TabResult::Replaced
}

/// What the prompt shows after the cursor for `matches`: a space before each
/// one, tmux's `complete_display` (prompt.c:1674 to :1680).
pub fn display(matches: &[String]) -> String {
    matches.iter().map(|m| format!(" {}", m)).collect()
}

#[cfg(test)]
#[path = "../tests-rs/test_prompt_complete.rs"]
mod tests;
