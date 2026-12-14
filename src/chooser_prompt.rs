//! The `(search) ` prompt of the choosers: choose-tree, choose-session and
//! choose-buffer share this one, as every tmux mode built on mode-tree.c
//! shares `mode_tree_set_prompt`.
//!
//! It takes the editing keys of the command prompt, in emacs and in vi style,
//! because tmux gives its key to the same prompt code
//! (mode-tree.c:1515-1560 at tag 3.8).

use crate::client::{command_prompt_key, is_altgr_char, vi_prompt_key, PromptKeyAction, ViPromptKey};
use crate::copy_mode::{prompt_edit, prompt_insert, prompt_paste_line};
use crossterm::event::{KeyCode, KeyModifiers};

/// What is drawn in front of the text.
pub const LABEL: &str = "(search) ";

/// The longest text typing or a paste can make, in bytes.
const LIMIT: usize = 256;

/// The open prompt. It lives as long as the prompt does, so each opening
/// starts empty, in insert mode and with nothing cut.
#[derive(Debug, Default)]
pub struct SearchPrompt {
    text: String,
    /// Characters between the cursor and the end, as `prompt_edit` counts.
    back: usize,
    /// What C-w last cut here, for C-y.
    saved: Option<String>,
    /// `status-keys vi`: in command mode.
    vi_command: bool,
}

/// What a key did to the prompt.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Still open.
    Open,
    /// Escape, C-c, C-g or C-[: closed, and the search is dropped.
    Cancelled,
    /// Enter: closed, with the text to search for, which may be empty.
    Search(String),
}

impl SearchPrompt {
    /// One key. `top_buffer` is only called for a C-y with nothing cut.
    pub fn key(
        &mut self,
        code: KeyCode,
        mods: KeyModifiers,
        status_keys_vi: bool,
        separators: &str,
        top_buffer: impl FnOnce() -> Option<String>,
    ) -> Outcome {
        let (code, mods) = if status_keys_vi {
            match vi_prompt_key(&mut self.vi_command, code, mods) {
                ViPromptKey::Key(code, mods) => (code, mods),
                ViPromptKey::Edit(name) => {
                    let _ = prompt_edit(&mut self.text, &mut self.back, &mut self.saved, separators, name, || None);
                    return Outcome::Open;
                }
                ViPromptKey::Done => return Outcome::Open,
            }
        } else {
            (code, mods)
        };
        // Shift changes no editing key.
        let mods = mods & (KeyModifiers::CONTROL | KeyModifiers::ALT);
        match code {
            KeyCode::Esc => Outcome::Cancelled,
            KeyCode::Enter => Outcome::Search(std::mem::take(&mut self.text)),
            KeyCode::Char(c) if mods.is_empty() || is_altgr_char(c, mods) => {
                self.insert(c.encode_utf8(&mut [0u8; 4]));
                Outcome::Open
            }
            _ => match command_prompt_key(&mut self.text, &mut self.back, &mut self.saved, separators, code, mods, top_buffer) {
                PromptKeyAction::Close => Outcome::Cancelled,
                _ => Outcome::Open,
            },
        }
    }

    /// A paste: its first line, at the cursor.
    pub fn paste(&mut self, data: &str) {
        self.insert(prompt_paste_line(data));
    }

    /// As much of `text` as still fits, at the cursor.
    fn insert(&mut self, text: &str) {
        let mut end = text.len().min(LIMIT.saturating_sub(self.text.len()));
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        prompt_insert(&mut self.text, self.back, &text[..end]);
    }

    /// What is drawn in `cols` columns, label included, and the column of the
    /// cursor in it. A text that does not fit scrolls with the cursor.
    pub fn window(&self, cols: usize) -> (String, usize) {
        let keep = self.text.chars().count().saturating_sub(self.back);
        let at = self.text.char_indices().nth(keep).map_or(self.text.len(), |(i, _)| i);
        let (shown, col) = crate::util::prompt_window(&self.text, at, cols.saturating_sub(LABEL.len()));
        (format!("{LABEL}{shown}"), LABEL.len() + col)
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_chooser_prompt.rs"]
mod tests;
