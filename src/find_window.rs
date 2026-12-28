//! find-window: which windows a pattern names.
//!
//! tmux (cmd-find-window.c) turns the command into a filter over every pane:
//! `#{C:pattern}` for the visible text, `#{m:*pattern*,#{window_name}}` and
//! `#{m:*pattern*,#{pane_title}}`. `-C`, `-N` and `-T` pick among the three
//! (none given is all of them), `-i` ignores case and `-r` reads the pattern
//! as a regular expression, without the stars. The window tree then opens on
//! the filter ([`FindWindow::pane_matches`]). `psmux find-window` from a shell
//! prints the windows that have a matching pane instead, for scripts
//! ([`FindWindow::listing`]).

use crate::format::{expand_format_for_pane, glob_match};
use crate::types::{AppState, Pane};

/// A parsed `find-window [-CiNrTZ] [-t target-pane] match-string`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FindWindow {
    pub pattern: String,
    pub content: bool,
    pub name: bool,
    pub title: bool,
    pub ignore_case: bool,
    pub regex: bool,
}

impl FindWindow {
    /// Reads the words after the command name. `-t` was applied before the
    /// command runs, and `-Z` zooms the pane that holds tmux's tree, which
    /// psmux draws over the whole window.
    pub fn parse<S: AsRef<str>>(args: &[S]) -> Result<Self, String> {
        if let Some(flag) = crate::cli::unknown_flag("find-window", args) {
            return Err(format!("unknown flag -{}", flag));
        }
        let words = crate::cli::expand_flag_clusters("find-window", args);
        let mut find = FindWindow {
            pattern: String::new(),
            content: false,
            name: false,
            title: false,
            ignore_case: false,
            regex: false,
        };
        let mut i = 0;
        while let Some(word) = words.get(i) {
            match word.as_str() {
                "--" => {
                    i += 1;
                    break;
                }
                "-C" => find.content = true,
                "-N" => find.name = true,
                "-T" => find.title = true,
                "-i" => find.ignore_case = true,
                "-r" => find.regex = true,
                "-Z" => {}
                "-t" => i += 1,
                _ => break,
            }
            i += 1;
        }
        match words.get(i..).unwrap_or(&[]) {
            [] => return Err("too few arguments (need at least 1)".to_string()),
            [pattern] => find.pattern = pattern.clone(),
            _ => return Err("too many arguments (need at most 1)".to_string()),
        }
        if !(find.content || find.name || find.title) {
            find.content = true;
            find.name = true;
            find.title = true;
        }
        Ok(find)
    }

    /// The matching windows, one `index: name []` line each.
    pub fn listing(&self, app: &AppState) -> String {
        // A pattern that is no regular expression matches nothing, as in tmux.
        let Some(matcher) = Matcher::new(self) else {
            return String::new();
        };
        let mut output = String::new();
        for (i, win) in app.windows.iter().enumerate() {
            if self.matches_window(&matcher, app, i) {
                output.push_str(&format!("{}: {} []\n", app.win_display_index(i), win.name));
            }
        }
        output
    }

    /// For every window, which of its panes match, in the order pane_index
    /// counts them. A window name that matches is every pane's match, as
    /// `#{window_name}` in tmux's filter is.
    pub fn pane_matches(&self, app: &AppState) -> Vec<Vec<bool>> {
        let matcher = Matcher::new(self);
        (0..app.windows.len())
            .map(|i| matcher.as_ref().map_or_else(Vec::new, |m| self.window_pane_matches(m, app, i).collect()))
            .collect()
    }

    fn matches_window(&self, matcher: &Matcher, app: &AppState, win_idx: usize) -> bool {
        (self.name && matcher.is_match(&app.windows[win_idx].name))
            || self.window_pane_matches(matcher, app, win_idx).any(|hit| hit)
    }

    fn window_pane_matches<'a>(
        &'a self,
        matcher: &'a Matcher,
        app: &'a AppState,
        win_idx: usize,
    ) -> impl Iterator<Item = bool> + 'a {
        let win = &app.windows[win_idx];
        let name_hit = self.name && matcher.is_match(&win.name);
        // In position order, floating panes last, as expand_format_for_pane
        // counts them (#767).
        let mut panes: Vec<&Pane> = Vec::new();
        crate::pane_colours::window_panes(win, |pane| panes.push(pane));
        panes.into_iter().enumerate().map(move |(pos, pane)| {
            name_hit
                || (self.title && matcher.is_match(&expand_format_for_pane("#{pane_title}", app, win_idx, pos)))
                || (self.content && matches_text(matcher, pane))
        })
    }
}

/// Whether a visible row matches, each without its trailing blanks (tmux's
/// window_pane_search). The live screen is searched, not the view of copy
/// mode, as tmux reads `wp->base`.
fn matches_text(matcher: &Matcher, pane: &Pane) -> bool {
    let Ok(term) = pane.live_parser().lock() else { return false };
    let screen = term.screen();
    let (rows, cols) = screen.size();
    (0..rows).any(|row| matcher.is_match(crate::copy_mode::capture_row_text(screen, row, 0..cols).trim_end()))
}

enum Matcher {
    Glob { pattern: String, ignore_case: bool },
    Regex(regex::Regex),
}

impl Matcher {
    fn new(find: &FindWindow) -> Option<Self> {
        if find.regex {
            regex::RegexBuilder::new(&find.pattern)
                .case_insensitive(find.ignore_case)
                .build()
                .ok()
                .map(Matcher::Regex)
        } else {
            Some(Matcher::Glob { pattern: format!("*{}*", find.pattern), ignore_case: find.ignore_case })
        }
    }

    fn is_match(&self, text: &str) -> bool {
        match self {
            Matcher::Glob { pattern, ignore_case } => glob_match(pattern, text, *ignore_case),
            Matcher::Regex(regex) => regex.is_match(text),
        }
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_find_window_match.rs"]
mod tests_find_window_match;
