//! customize-mode: the list of options and the prompts over it.
//!
//! Both server modes answer the client's requests with these functions, so the
//! list behaves the same in each. What is typed lives here, in
//! `Mode::CustomizeMode`, and the client sends one line per key: a key sent
//! before the screen has caught up adds to the text as it is now, and no value
//! travels as a command line, where its quotes, its spaces and what follows a
//! `;` would be read as the command's own.

use crate::choose_tree::SearchDir;
use crate::types::{AppState, CustomizePrompt, Mode};
use crossterm::event::{KeyCode, KeyModifiers};
use std::time::Instant;

/// How many rows of the list the server takes a client to show. Clients differ
/// in height, and each moves the list further when the selected row would be
/// outside its own (`scroll_to_show`).
const PAGE: usize = 20;

/// Whether the list shows the option `name` under `filter`: the filter is a
/// part of the name, in any case.
pub fn filter_hit(name: &str, filter: &str) -> bool {
    filter.is_empty() || name.to_lowercase().contains(&filter.to_lowercase())
}

/// The options the list shows, as indexes into `options`.
fn visible(options: &[(String, String, String)], filter: &str) -> Vec<usize> {
    options
        .iter()
        .enumerate()
        .filter(|(_, (name, _, _))| filter_hit(name, filter))
        .map(|(i, _)| i)
        .collect()
}

/// The first row to draw so that row `at` is one of the `rows` drawn, staying
/// as close to `scroll` as that allows.
pub fn scroll_to_show(scroll: usize, at: usize, rows: usize) -> usize {
    if at < scroll {
        at
    } else if rows > 0 && at >= scroll + rows {
        at + 1 - rows
    } else {
        scroll
    }
}

/// The key the list acts on for `code` with `mods`, while no prompt is open.
/// C-g and C-[ close it and C-p, C-n, C-b and C-f move, as in tmux
/// (mode-tree.c:1640-1692 in 3.8) and the choosers. Any other character with
/// Ctrl or Alt is not the list's: C-d must not reset an option.
pub fn list_key(code: KeyCode, mods: KeyModifiers) -> KeyCode {
    use crate::choose_tree::ModeKey;
    match crate::choose_tree::mode_tree_alias(code, mods, false) {
        Some(ModeKey::Exit) => KeyCode::Esc,
        Some(ModeKey::Up) => KeyCode::Up,
        Some(ModeKey::Down) => KeyCode::Down,
        Some(ModeKey::PageUp) => KeyCode::PageUp,
        Some(ModeKey::PageDown) => KeyCode::PageDown,
        _ => match code {
            KeyCode::Char('[') if mods == KeyModifiers::CONTROL => KeyCode::Esc,
            KeyCode::Char(_) if mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => KeyCode::Null,
            _ => code,
        },
    }
}

/// Open the list.
pub fn open(app: &mut AppState) {
    let options = crate::server::option_catalog::build_option_list(app);
    crate::copy_mode::park_pane_mode(app);
    app.mode = Mode::CustomizeMode {
        options,
        selected: 0,
        scroll_offset: 0,
        prompt: None,
        edit: crate::prompt::Prompt::default(),
        filter: String::new(),
        search: String::new(),
    };
}

/// Move the selection by `delta` rows. Nothing moves while a prompt is open.
/// Like the functions below, returns whether there is something to redraw.
pub fn navigate(app: &mut AppState, delta: i32) -> bool {
    let Mode::CustomizeMode { options, selected, scroll_offset, filter, prompt: None, .. } = &mut app.mode else {
        return false;
    };
    let rows = visible(options, filter);
    if rows.is_empty() {
        return false;
    }
    let at = rows.iter().position(|i| i == selected).unwrap_or(0);
    let step = delta.unsigned_abs() as usize;
    let to = if delta > 0 { at.saturating_add(step).min(rows.len() - 1) } else { at.saturating_sub(step) };
    *selected = rows[to];
    *scroll_offset = scroll_to_show(*scroll_offset, to, PAGE);
    true
}

/// Open a prompt, its cursor at the end of the text it starts with: the value
/// of the selected option (tmux window-customize.c:2244 at tag 3.8), nothing
/// for a search and the filter as it is for a filter (mode-tree.c:1773 to
/// :1794). A new Prompt has nothing cut for C-y and starts in insert mode.
pub fn open_prompt(app: &mut AppState, kind: CustomizePrompt) -> bool {
    let Mode::CustomizeMode { options, selected, prompt, edit, filter, .. } = &mut app.mode else {
        return false;
    };
    if prompt.is_some() {
        return false;
    }
    let text = match kind {
        // A filter that matches nothing leaves no row to edit.
        CustomizePrompt::Value => match options.get(*selected) {
            Some((name, value, _)) if filter_hit(name, filter) => value.clone(),
            _ => return false,
        },
        CustomizePrompt::Search => String::new(),
        CustomizePrompt::Filter => filter.clone(),
    };
    *edit = crate::prompt::Prompt::with_text(&text);
    *prompt = Some(kind);
    true
}

/// A key at the open prompt, by its name (`C-a`, `M-b`, `Left`, `Enter`,
/// `Escape`): it goes to the prompt (crate::prompt::Prompt), which edits,
/// follows `status-keys vi`, and closes or is answered, as every prompt is.
pub fn edit_key(app: &mut AppState, key: &str) -> Submitted {
    let Some((code, mods)) = crate::prompt::key_of_name(key) else {
        return Submitted::Nothing;
    };
    match crate::input::server_prompt_key(app, code, mods) {
        Some(result) => prompt_result(app, result),
        None => Submitted::Nothing,
    }
}

/// Characters typed at the open prompt, which are keys like any other (in
/// vi command mode, `x` deletes). A key that closes the prompt drops what
/// follows.
pub fn edit_text(app: &mut AppState, text: &str) -> Submitted {
    match crate::input::server_prompt_type(app, text) {
        Some((result, _)) => prompt_result(app, result),
        None => Submitted::Nothing,
    }
}

/// A paste at the open prompt, by every prompt's paste rule
/// (`Prompt::paste`): its first line goes in at the cursor and its line end
/// is Enter. What follows is dropped: the list's keys are the client's.
pub fn edit_paste(app: &mut AppState, text: &str) -> Submitted {
    match crate::input::server_prompt_paste(app, text) {
        Some((result, _)) => prompt_result(app, result),
        None => Submitted::Nothing,
    }
}

/// What a key or a paste did at the prompt.
pub(crate) fn prompt_result(app: &mut AppState, result: crate::prompt::KeyResult) -> Submitted {
    match result {
        crate::prompt::KeyResult::Handled => Submitted::Redraw,
        crate::prompt::KeyResult::Closed => {
            cancel(app);
            Submitted::Redraw
        }
        crate::prompt::KeyResult::Accepted(text) => {
            if matches!(app.mode, Mode::CustomizeMode { prompt: Some(CustomizePrompt::Search | CustomizePrompt::Filter), .. }) {
                // The prompt has added the text to the search history; this
                // keeps the history to its length.
                crate::copy_mode::remember_search(app, &text);
            }
            match submit_text(app, text) {
                Submitted::Nothing => Submitted::Redraw,
                done => done,
            }
        }
    }
}

/// `customize-edit-update`: the whole value at once, from a client older than
/// this server.
pub fn edit_update(app: &mut AppState, text: String) -> bool {
    let Mode::CustomizeMode { prompt: Some(CustomizePrompt::Value), edit, .. } = &mut app.mode else {
        return false;
    };
    *edit = crate::prompt::Prompt::with_text(&text);
    true
}

/// Close the open prompt and leave everything as it was.
pub fn cancel(app: &mut AppState) -> bool {
    let Mode::CustomizeMode { prompt, edit, .. } = &mut app.mode else {
        return false;
    };
    *edit = crate::prompt::Prompt::default();
    prompt.take().is_some()
}

/// What Enter at a prompt came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Submitted {
    /// No prompt is open.
    Nothing,
    /// Only the list, or the status line, changed.
    Redraw,
    /// This option now has this value.
    Set(String, String),
}

/// `customize-edit-confirm`, Enter at the open prompt from a client older
/// than this server: answer it with what it holds.
pub fn submit(app: &mut AppState) -> Submitted {
    let Mode::CustomizeMode { prompt: Some(_), edit, .. } = &mut app.mode else {
        return Submitted::Nothing;
    };
    let text = edit.text().to_string();
    submit_text(app, text)
}

/// The open prompt answered with `text`. A value the option refuses goes back
/// into the prompt, with the reason on the status line.
fn submit_text(app: &mut AppState, text: String) -> Submitted {
    let Mode::CustomizeMode { options, selected, prompt, edit, search, .. } = &mut app.mode else {
        return Submitted::Nothing;
    };
    match *prompt {
        None => Submitted::Nothing,
        Some(CustomizePrompt::Value) => {
            let name = options[*selected].0.clone();
            if let Err(error) = crate::server::options::apply_set_option(app, &name, &text, true) {
                app.status_message = Some((format!("set-option: {}", error), Instant::now(), None));
                if let Mode::CustomizeMode { edit, .. } = &mut app.mode {
                    let refused = crate::prompt::Prompt::with_text(&text);
                    *edit = refused;
                }
                return Submitted::Redraw;
            }
            app.user_set_options.insert(name.clone());
            if let Mode::CustomizeMode { options, selected, .. } = &mut app.mode {
                options[*selected].1 = text.clone();
            }
            cancel(app);
            Submitted::Set(name, text)
        }
        Some(CustomizePrompt::Search) => {
            // An empty search forgets the last one, so `n` has nothing to
            // repeat (mode-tree.c, mode_tree_search_callback).
            *search = text;
            *edit = crate::prompt::Prompt::default();
            cancel(app);
            search_again(app, SearchDir::Forward);
            Submitted::Redraw
        }
        Some(CustomizePrompt::Filter) => {
            cancel(app);
            set_filter(app, text);
            Submitted::Redraw
        }
    }
}

/// Select the next option whose name holds the last search, or the one before:
/// `n` and `N`. A search in lower case ignores case, and both ways wrap around
/// (mode-tree.c:1181 to :1270).
pub fn search_again(app: &mut AppState, dir: SearchDir) -> bool {
    let Mode::CustomizeMode { options, selected, scroll_offset, filter, search, prompt: None, .. } = &mut app.mode else {
        return false;
    };
    if search.is_empty() {
        return false;
    }
    let rows = visible(options, filter);
    let at = rows.iter().position(|i| i == selected).unwrap_or(0);
    let icase = crate::choose_tree::search_ignores_case(search);
    let found = crate::choose_tree::search_step(rows.len(), at, dir, |row| {
        crate::choose_tree::search_hit(&options[rows[row]].0, search, icase)
    });
    let Some(to) = found else { return false };
    *selected = rows[to];
    *scroll_offset = scroll_to_show(*scroll_offset, to, PAGE);
    true
}

/// Show only the options whose name holds `text`, or all of them when it is
/// empty, and select the first.
pub fn set_filter(app: &mut AppState, text: String) -> bool {
    let Mode::CustomizeMode { options, selected, scroll_offset, filter, .. } = &mut app.mode else {
        return false;
    };
    *filter = text;
    if let Some(first) = visible(options, filter).first() {
        *selected = *first;
    }
    *scroll_offset = 0;
    true
}

/// Give the selected option its default back. Returns its name, or None when
/// it has no default or a prompt is open.
pub fn reset(app: &mut AppState) -> Option<String> {
    let Mode::CustomizeMode { options, selected, filter, prompt: None, .. } = &app.mode else {
        return None;
    };
    let name = options.get(*selected).map(|row| row.0.clone()).filter(|name| filter_hit(name, filter))?;
    crate::server::option_catalog::default_for(&name)?;
    crate::server::options::reset_option_to_default(app, &name);
    let value = crate::server::options::get_option_value(app, &name);
    if let Mode::CustomizeMode { options, selected, .. } = &mut app.mode {
        options[*selected].1 = value;
    }
    Some(name)
}

/// The byte offset of the cursor in the text of the open prompt.
pub fn cursor_byte(text: &str, back: usize) -> usize {
    match back {
        0 => text.len(),
        back => text.char_indices().rev().nth(back - 1).map_or(0, |(i, _)| i),
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_customize_prompts.rs"]
mod tests;
