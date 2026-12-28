//! Every prompt's line editing: the parts of tmux's prompt.c psmux has, in
//! one place. tmux 3.8 wrapped "the basic prompt mechanics (draw, editing,
//! etc)" into prompt*.c so that they "do not depend on a client" (51d037e88);
//! this module is that for psmux.
//!
//! A prompt is a [`Prompt`]. Whoever opens one hands it each key
//! ([`Prompt::key`]) or paste ([`Prompt::paste`]) and acts on the
//! [`KeyResult`]: still open, closed, or accepted with the text. Typing, the
//! editing keys, `status-keys vi`, Tab completion, the history and the rule
//! for a paste all live in the prompt, so a prompt cannot have some of them
//! and miss the others. The caller decides only what a prompt is for: its
//! label, its first text, which history it walks, and what an accepted text
//! does.
//!
//! The lower layer below, [`prompt_edit`] and the key translations, is this
//! module's own. The one caller left outside it is the server's fallback
//! command prompt (`Mode::CommandPrompt`), which no client draws and only
//! `input::handle_key` edits; tests-rs/test_prompt_callers.rs names it and
//! fails on any other.

use crossterm::event::{KeyCode, KeyModifiers};

/// How a prompt opens, tmux's `prompt_create_data` (prompt.c:161 at tag 3.8a).
#[derive(Debug, Clone, Copy, Default)]
pub struct PromptSpec<'a> {
    /// What is drawn in front of the text, such as `"(search) "`.
    pub label: &'a str,
    /// The text the prompt opens with. The cursor starts at its end.
    pub initial: &'a str,
    /// The longest text typing or a paste can make, in bytes. None: no limit.
    pub limit: Option<usize>,
    /// A prompt of tmux's `command` type: Tab completes a command, an option
    /// or an alias (prompt.c:1311 and :1695 at tag 3.8a). At any other type
    /// Tab does nothing.
    pub completes: bool,
}

/// What a prompt needs from whoever opened it, given with every key, as tmux
/// reads `status-keys`, `word-separators` and the paste buffers when a key
/// comes.
pub struct PromptEnv<'a> {
    /// `status-keys vi`: Escape enters command mode instead of closing.
    pub status_keys_vi: bool,
    /// The `word-separators` option, for C-w and the word motions.
    pub separators: &'a str,
    /// The history Up and Down walk and Enter adds to. tmux keeps one per
    /// prompt type (prompt-history.c at tag 3.8a); which one a prompt uses is
    /// its opener's choice. None: no history.
    pub history: Option<&'a mut Vec<String>>,
    /// The top paste buffer, asked for only by a C-y with nothing cut.
    pub top_buffer: &'a mut dyn FnMut() -> Option<String>,
    /// The `command-alias` names, asked for only by a Tab that completes.
    pub aliases: &'a mut dyn FnMut() -> Vec<String>,
}

/// What a key or a paste did to a prompt, tmux's `prompt_key_result`
/// (tmux.h:2148-2153 at tag 3.8a) with the accepted text carried along.
#[derive(Debug, PartialEq, Eq)]
pub enum KeyResult {
    /// The prompt took the key and is still open.
    Handled,
    /// Escape, C-c, C-g or C-[ (or `q` in vi command mode): closed, and the
    /// text is dropped.
    Closed,
    /// Enter: closed, with the text, which may be empty.
    Accepted(String),
}

/// One open prompt. It lives as long as the prompt does, so each opening
/// starts in insert mode, with nothing cut and at the newest history entry.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Prompt {
    label: String,
    text: String,
    /// Characters between the cursor and the end, as [`prompt_edit`] counts.
    back: usize,
    /// What C-w last cut here, for C-y (tmux's `prompt_saved`).
    saved: Option<String>,
    /// `status-keys vi`: in command mode.
    vi_command: bool,
    /// Where Up and Down are in the history (crate::prompt::search_history_step).
    history_pos: Option<usize>,
    /// The names the last Tab found and could not narrow down, shown after
    /// the cursor until the next key (prompt.c:1224 to :1229 at tag 3.8a).
    matches: Option<Vec<String>>,
    limit: Option<usize>,
    completes: bool,
}

impl Prompt {
    pub fn new(spec: PromptSpec) -> Self {
        let mut prompt = Prompt {
            label: spec.label.to_string(),
            limit: spec.limit,
            completes: spec.completes,
            ..Default::default()
        };
        prompt.insert(spec.initial);
        prompt
    }

    /// A prompt with no label or limit that opens on `initial`, as the
    /// server's prompts open.
    pub fn with_text(initial: &str) -> Self {
        Prompt::new(PromptSpec { initial, ..Default::default() })
    }

    /// A prompt on `text` with the cursor `back` characters before its end,
    /// for the tests of the prompts that hold one.
    #[cfg(test)]
    pub fn with_cursor(text: &str, back: usize) -> Self {
        let mut prompt = Self::with_text(text);
        prompt.back = back.min(text.chars().count());
        prompt
    }

    /// One key, as tmux's `prompt_key` takes it (prompt.c:1214 at tag 3.8a).
    pub fn key(&mut self, code: KeyCode, mods: KeyModifiers, env: &mut PromptEnv) -> KeyResult {
        // Any key drops the matches a Tab showed; a Tab works them out again.
        self.matches = None;
        let (code, mods) = if env.status_keys_vi {
            match vi_prompt_key(&mut self.vi_command, code, mods) {
                ViPromptKey::Key(code, mods) => (code, mods),
                ViPromptKey::Edit(name) => {
                    let _ = prompt_edit(&mut self.text, &mut self.back, &mut self.saved, env.separators, name, || None);
                    return KeyResult::Handled;
                }
                ViPromptKey::Done => return KeyResult::Handled,
            }
        } else {
            (code, mods)
        };
        // Shift changes no editing key.
        let mods = mods & (KeyModifiers::CONTROL | KeyModifiers::ALT);
        match code {
            KeyCode::Esc => KeyResult::Closed,
            KeyCode::Enter => self.accept(env),
            KeyCode::Char(c) if mods.is_empty() || is_altgr_char(c, mods) => {
                self.insert(c.encode_utf8(&mut [0u8; 4]));
                KeyResult::Handled
            }
            _ => {
                let top_buffer = &mut *env.top_buffer;
                let aliases = &mut *env.aliases;
                let action = command_prompt_key_completing(
                    &mut self.text,
                    &mut self.back,
                    &mut self.saved,
                    env.separators,
                    code,
                    mods,
                    top_buffer,
                    self.completes.then_some(aliases),
                );
                match action {
                    PromptKeyAction::Close => return KeyResult::Closed,
                    PromptKeyAction::HistoryUp => self.walk_history(true, env),
                    PromptKeyAction::HistoryDown => self.walk_history(false, env),
                    PromptKeyAction::Matches(list) => self.matches = Some(list),
                    PromptKeyAction::Edited => {}
                }
                KeyResult::Handled
            }
        }
    }

    /// A paste, which tmux's prompt takes as the keys it is made of: the text
    /// up to the first line end goes in at the cursor, and that line end is
    /// Enter. What follows it is returned, for the caller to send where keys
    /// go once the prompt is closed. Other control characters are keys with no
    /// use here (a Tab completes nothing in a paste), so they are dropped.
    pub fn paste<'p>(&mut self, data: &'p str, env: &mut PromptEnv) -> (KeyResult, &'p str) {
        self.matches = None;
        let end = data.find(['\r', '\n']).unwrap_or(data.len());
        let line: String = data[..end].chars().filter(|c| !c.is_control()).collect();
        self.insert(&line);
        if end == data.len() {
            return (KeyResult::Handled, "");
        }
        let rest = &data[end..];
        let rest = rest
            .strip_prefix("\r\n")
            .or_else(|| rest.strip_prefix('\r'))
            .or_else(|| rest.strip_prefix('\n'))
            .unwrap_or(rest);
        (self.accept(env), rest)
    }

    /// The next prompt of `command-prompt -p a,b`: the same prompt with a new
    /// first text, as tmux's prompt_update gives it a new buffer and keeps
    /// the rest (prompt.c:278 at tag 3.8a). What C-w cut and vi command mode
    /// carry over; the history walk starts again from the newest entry.
    pub fn update(&mut self, initial: &str) {
        self.text.clear();
        self.back = 0;
        self.history_pos = None;
        self.matches = None;
        self.insert(initial);
    }

    /// A key by its tmux name (`C-a`, `Left`, `BSpace`), as the server's
    /// prompts get their keys from the client, or one typed character. A name
    /// that is no key changes nothing.
    pub fn key_name(&mut self, name: &str, env: &mut PromptEnv) -> KeyResult {
        match key_of_name(name) {
            Some((code, mods)) => self.key(code, mods, env),
            None => KeyResult::Handled,
        }
    }

    /// Text typed as keys, one character at a time, as `send-keys -l` and the
    /// client's typed characters reach the server. A line end is Enter, and
    /// what follows the key that closed the prompt is returned, for the
    /// caller to hand on as keys.
    pub fn type_text<'t>(&mut self, text: &'t str, env: &mut PromptEnv) -> (KeyResult, &'t str) {
        for (i, c) in text.char_indices() {
            let code = match c {
                '\r' | '\n' => KeyCode::Enter,
                '\x1b' => KeyCode::Esc,
                '\x08' | '\x7f' => KeyCode::Backspace,
                '\t' => KeyCode::Tab,
                c if c.is_control() => continue,
                c => KeyCode::Char(c),
            };
            let result = self.key(code, KeyModifiers::NONE, env);
            if result != KeyResult::Handled {
                return (result, &text[i + c.len_utf8()..]);
            }
        }
        (KeyResult::Handled, "")
    }

    /// The text so far.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Characters between the cursor and the end of the text.
    pub fn back(&self) -> usize {
        self.back
    }

    /// Whether `status-keys vi` command mode is on, which the command prompt
    /// draws in `message-command-style`.
    pub fn vi_command(&self) -> bool {
        self.vi_command
    }

    /// The names a Tab could not narrow down, while the cursor is at the end
    /// of the line they were found for (prompt_draw_complete, prompt.c:368).
    pub fn matches(&self) -> Option<&[String]> {
        self.matches.as_deref().filter(|_| self.back == 0)
    }

    /// What is drawn in `cols` columns, label included, and the column of the
    /// cursor in it. A text that does not fit scrolls with the cursor.
    pub fn window(&self, cols: usize) -> (String, usize) {
        let keep = self.text.chars().count().saturating_sub(self.back);
        let at = self.text.char_indices().nth(keep).map_or(self.text.len(), |(i, _)| i);
        let label = crate::util::grid_width(&self.label);
        let (shown, col) = crate::util::prompt_window(&self.text, at, cols.saturating_sub(label));
        (format!("{}{shown}", self.label), label + col)
    }

    /// Enter: tmux adds a text that is not empty to the prompt's history
    /// (prompt.c:1446 to :1452 at tag 3.8a), skipping a repeat of the newest
    /// entry (prompt_add_history, prompt-history.c:173).
    fn accept(&mut self, env: &mut PromptEnv) -> KeyResult {
        let text = std::mem::take(&mut self.text);
        self.back = 0;
        if let Some(history) = env.history.as_deref_mut() {
            if !text.is_empty() && history.last() != Some(&text) {
                history.push(text.clone());
            }
        }
        KeyResult::Accepted(text)
    }

    /// Up or Down: the older or newer history entry, with the cursor at its end.
    fn walk_history(&mut self, up: bool, env: &PromptEnv) {
        let Some(history) = env.history.as_deref() else { return };
        if let Some(text) = search_history_step(history, &mut self.history_pos, up) {
            self.text = text;
            self.back = 0;
        }
    }

    /// As much of `text` as still fits, at the cursor.
    fn insert(&mut self, text: &str) {
        let room = self.limit.map_or(usize::MAX, |limit| limit.saturating_sub(self.text.len()));
        let mut end = text.len().min(room);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        prompt_insert(&mut self.text, self.back, &text[..end]);
    }
}

/// The key a tmux key name (`C-a`, `Left`, `BSpace`) or one character
/// stands for. One character is that key whatever it is, a space included,
/// which the name parser would trim away.
pub fn key_of_name(name: &str) -> Option<(KeyCode, KeyModifiers)> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Some((KeyCode::Char(c), KeyModifiers::NONE));
    }
    crate::config::parse_key_string(name)
}

// The key translations: which keys are text, and what a key means in
// `status-keys vi` command mode.

/// True for a character AltGr produced. Windows reports AltGr as Ctrl+Alt, so
/// `@ { } [ ] \ | ~` on German, Czech and similar layouts arrive as Char with
/// CONTROL and ALT both set; a genuine Ctrl+Alt chord carries a lowercase
/// letter instead. Same rule as `normalize_key_for_binding` and the pane arms.
pub(crate) fn is_altgr_char(c: char, mods: KeyModifiers) -> bool {
    mods.contains(KeyModifiers::CONTROL)
        && mods.contains(KeyModifiers::ALT)
        && !c.is_ascii_lowercase()
}

/// What a key typed at the client's command prompt asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PromptKeyAction {
    /// C-c, C-g or C-[: cancel the prompt, as Escape does.
    Close,
    /// Up or C-p: the caller recalls an older entry from the history.
    HistoryUp,
    /// Down or C-n: a newer one.
    HistoryDown,
    /// Tab found these names and could not narrow them down; the
    /// prompt shows them after the cursor (copy_mode::PromptEdit::Matches).
    Matches(Vec<String>),
    /// The editor took the key, or had no use for it. Either way it stops at
    /// the prompt.
    Edited,
}

/// What a key does at the command prompt with `status-keys vi`.
#[derive(Debug, PartialEq)]
pub(crate) enum ViPromptKey {
    /// Handle this key the way the prompt handles a typed key.
    Key(KeyCode, KeyModifiers),
    /// Run this prompt editor action (`copy_mode::prompt_edit`) and nothing more.
    Edit(&'static str),
    /// Nothing more: a change of mode, or a key command mode has no use for.
    Done,
}

/// tmux's prompt_translate_key (prompt.c:784 to :930 at tag 3.8). In insert
/// mode Escape (or C-[) enters command mode and steps the cursor back one, and
/// every other key is typed as usual. In command mode a key is a vi command:
/// `i`, `a`, `A`, `I`, `C`, `s` and `S` go back to insert mode, the motions
/// and edits become the editing keys they stand for, Enter, C-c and C-h still
/// work, and anything else does nothing.
pub(crate) fn vi_prompt_key(command_mode: &mut bool, code: KeyCode, mods: KeyModifiers) -> ViPromptKey {
    use ViPromptKey::{Done, Edit, Key};
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let escape = matches!(code, KeyCode::Esc) || (ctrl && code == KeyCode::Char('['));
    if !*command_mode {
        if escape {
            *command_mode = true;
            return Edit("left");
        }
        return Key(code, mods);
    }
    let ch = match code {
        KeyCode::Char(c) if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => Some(c),
        _ => None,
    };
    let none = KeyModifiers::NONE;
    match (code, ch) {
        (KeyCode::Backspace, _) => return Key(KeyCode::Left, none),
        (_, Some('A' | 'I' | 'C' | 's' | 'a')) => *command_mode = false,
        (_, Some('S')) => {
            *command_mode = false;
            return Key(KeyCode::Char('u'), KeyModifiers::CONTROL);
        }
        (_, Some('i')) => {
            *command_mode = false;
            return Done;
        }
        _ if escape => return Done,
        _ => {}
    }
    match (code, ch) {
        (_, Some('A' | '$')) => Key(KeyCode::End, none),
        (_, Some('I' | '0' | '^')) => Key(KeyCode::Home, none),
        (_, Some('C' | 'D')) => Key(KeyCode::Char('k'), KeyModifiers::CONTROL),
        (_, Some('X')) => Key(KeyCode::Backspace, none),
        (_, Some('b')) => Key(KeyCode::Char('b'), KeyModifiers::ALT),
        (_, Some('B')) => Edit("vi-bigb"),
        (_, Some('d')) => Key(KeyCode::Char('u'), KeyModifiers::CONTROL),
        (_, Some('e')) => Edit("vi-e"),
        (_, Some('E')) => Edit("vi-bige"),
        (_, Some('w')) => Edit("vi-w"),
        (_, Some('W')) => Edit("vi-bigw"),
        (_, Some('p')) => Key(KeyCode::Char('y'), KeyModifiers::CONTROL),
        (_, Some('q')) => Key(KeyCode::Char('c'), KeyModifiers::CONTROL),
        (KeyCode::Delete, _) | (_, Some('s' | 'x')) => Key(KeyCode::Delete, none),
        (KeyCode::Down, _) | (_, Some('j')) => Key(KeyCode::Down, none),
        (KeyCode::Left, _) | (_, Some('h')) => Key(KeyCode::Left, none),
        (KeyCode::Right, _) | (_, Some('a' | 'l')) => Key(KeyCode::Right, none),
        (KeyCode::Up, _) | (_, Some('k')) => Key(KeyCode::Up, none),
        (KeyCode::Enter, _) => Key(code, mods),
        (KeyCode::Char('h' | 'c'), _) if ctrl => Key(code, mods),
        _ => Done,
    }
}

/// One key at the client's command prompt, other than text, Enter and Escape.
///
/// The editing itself is `copy_mode::prompt_edit`, the editor the copy mode
/// prompts and the rename overlay already share, reached by the tmux name of
/// the key. C-c and C-g cancel tmux's prompt the way Escape does
/// (`status.c:1671` to `:1674`) and C-[ IS Escape.
pub(crate) fn command_prompt_key(
    buf: &mut String,
    back: &mut usize,
    saved: &mut Option<String>,
    separators: &str,
    code: KeyCode,
    mods: KeyModifiers,
    top_buffer: impl FnOnce() -> Option<String>,
) -> PromptKeyAction {
    command_prompt_key_completing(buf, back, saved, separators, code, mods, top_buffer, None::<fn() -> Vec<String>>)
}

/// [`command_prompt_key`] at a prompt that may complete with Tab: `aliases` is Some at a prompt of tmux's `command` type
/// (copy_mode::prompt_edit_completing).
#[allow(clippy::too_many_arguments)]
pub(crate) fn command_prompt_key_completing(
    buf: &mut String,
    back: &mut usize,
    saved: &mut Option<String>,
    separators: &str,
    code: KeyCode,
    mods: KeyModifiers,
    top_buffer: impl FnOnce() -> Option<String>,
    aliases: Option<impl FnOnce() -> Vec<String>>,
) -> PromptKeyAction {
    if let KeyCode::Char(c) = code {
        if mods.contains(KeyModifiers::CONTROL)
            && matches!(c.to_ascii_lowercase(), 'c' | 'g' | '[')
        {
            return PromptKeyAction::Close;
        }
    }
    let name = crate::config::format_key_binding(&(code, mods));
    match prompt_edit_completing(buf, back, saved, separators, &name, top_buffer, aliases) {
        PromptEdit::HistoryUp => PromptKeyAction::HistoryUp,
        PromptEdit::HistoryDown => PromptKeyAction::HistoryDown,
        PromptEdit::Matches(list) => PromptKeyAction::Matches(list),
        _ => PromptKeyAction::Edited,
    }
}

// The editor itself, on a bare string and cursor.

/// What a key did to the input of a copy-mode prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptEdit {
    /// The key edited the input or moved the cursor.
    Edited,
    /// Up or C-p: the caller recalls an older entry from the history.
    HistoryUp,
    /// Down or C-n: a newer entry.
    HistoryDown,
    /// Tab found several names and had nothing more to put in: the
    /// prompt shows them after the cursor until the next key
    /// (crate::prompt_complete).
    Matches(Vec<String>),
    /// Not a line editing key.
    Other,
}

/// Apply one line editing key to a copy-mode prompt's `input`, whose cursor
/// sits `back` characters before the end. The keys are the subset of tmux's
/// prompt editor (prompt.c `prompt_key`, the `process_key` switch) that has a
/// meaning here: Left, Right, Home, End and their emacs spellings C-b, C-f,
/// C-a, C-e, Backspace and Delete at the cursor, C-u clears, C-k cuts to the
/// end, C-w cuts the word before the cursor, M-f and C-Right move to the end
/// of the next word, M-b and C-Left to the start of the word before, C-t
/// transposes the characters at the cursor, C-y inserts what C-w last cut or
/// else the top paste buffer, and Space inserts a space, which arrives as a
/// key of its own and used to be dropped (discussion #694).
///
/// `separators` is the `word-separators` option, which C-w and the word keys
/// split words with, as tmux's prompt does. `saved` is what C-w last cut at
/// this prompt, tmux's `prompt_saved`. The caller keeps it for as long as the
/// prompt is open and clears it when a prompt opens. `top_buffer` gives the
/// top paste buffer, and is only called for a C-y with nothing saved, because
/// the client's prompts have to ask the server for it.
///
/// Tab is not an editing key here: a prompt that completes with Tab calls
/// [`prompt_edit_completing`].
pub fn prompt_edit(
    input: &mut String,
    back: &mut usize,
    saved: &mut Option<String>,
    separators: &str,
    key: &str,
    top_buffer: impl FnOnce() -> Option<String>,
) -> PromptEdit {
    prompt_edit_completing(input, back, saved, separators, key, top_buffer, None::<fn() -> Vec<String>>)
}

/// [`prompt_edit`] at a prompt that may complete with Tab. `aliases` is Some
/// at a prompt of tmux's `command` type, the only type where Tab completes
/// (prompt.c:1695 at tag 3.8a), and gives the `command-alias` names
/// when there is a word to complete (crate::prompt_complete::complete).
/// With None, Tab is no editing key, as at a search prompt.
pub fn prompt_edit_completing(
    input: &mut String,
    back: &mut usize,
    saved: &mut Option<String>,
    separators: &str,
    key: &str,
    top_buffer: impl FnOnce() -> Option<String>,
    aliases: Option<impl FnOnce() -> Vec<String>>,
) -> PromptEdit {
    // Tab is handled and stops at the prompt even when nothing completes
    // (prompt.c:1311 to :1314).
    if key.eq_ignore_ascii_case("tab") {
        let Some(aliases) = aliases else { return PromptEdit::Other };
        return match crate::prompt_complete::complete(input, back, aliases) {
            crate::prompt_complete::TabResult::Matches(list) => PromptEdit::Matches(list),
            _ => PromptEdit::Edited,
        };
    }
    let mut chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut b = (*back).min(len);
    let idx = len - b;
    let result = match key.to_ascii_lowercase().as_str() {
        "space" => { chars.insert(idx, ' '); PromptEdit::Edited }
        "left" | "c-b" => { if b < len { b += 1; } PromptEdit::Edited }
        "right" | "c-f" => { b = b.saturating_sub(1); PromptEdit::Edited }
        "home" | "c-a" => { b = len; PromptEdit::Edited }
        "end" | "c-e" => { b = 0; PromptEdit::Edited }
        "backspace" | "bspace" | "c-h" => {
            if idx > 0 { chars.remove(idx - 1); }
            PromptEdit::Edited
        }
        "delete" | "dc" | "c-d" => {
            if b > 0 { chars.remove(idx); b -= 1; }
            PromptEdit::Edited
        }
        "c-u" => { chars.clear(); b = 0; PromptEdit::Edited }
        "c-k" => { chars.truncate(idx); b = 0; PromptEdit::Edited }
        // tmux cuts back to where M-b would go (status.c:1558 to :1597).
        "c-w" => {
            let start = prompt_backward_word(&chars, idx, separators);
            // tmux keeps the cut for C-y, even an empty one, which then makes
            // C-y insert nothing rather than the paste buffer
            // (status.c:1583 to :1587).
            *saved = Some(chars.drain(start..idx).collect());
            PromptEdit::Edited
        }
        "m-f" | "c-right" => {
            b = len - prompt_forward_word(&chars, idx, separators);
            PromptEdit::Edited
        }
        "m-b" | "c-left" => {
            b = len - prompt_backward_word(&chars, idx, separators);
            PromptEdit::Edited
        }
        // tmux inserts what C-w last cut, and only when nothing was cut the
        // top paste buffer, up to its first control character. The cursor
        // ends after the inserted text (status_prompt_paste, status.c:1186 to
        // :1245, called from :1645).
        "c-y" => {
            let text = match saved {
                Some(cut) => cut.clone(),
                None => top_buffer().map(|t| prompt_paste_line(&t).to_string()).unwrap_or_default(),
            };
            chars.splice(idx..idx, text.chars());
            PromptEdit::Edited
        }
        // tmux steps the cursor right first unless it is at the end, so inside
        // the line the characters either side of the cursor change places and
        // at the end the last two do. The cursor ends after the pair. At the
        // start, or with fewer than two characters, nothing changes
        // (status.c:1649 to :1661).
        "c-t" => {
            let at = if idx < len { idx + 1 } else { idx };
            if at >= 2 {
                chars.swap(at - 2, at - 1);
                b = len - at;
            }
            PromptEdit::Edited
        }
        "up" | "c-p" => PromptEdit::HistoryUp,
        "down" | "c-n" => PromptEdit::HistoryDown,
        // The vi command mode word motions (status-keys vi): w and W to the
        // start of the next word, e and E to the end of this one, B to the
        // start of the word before. The capital ones split on spaces only
        // (prompt.c:1392 to :1407 at tag 3.8).
        "vi-w" => { b = len - prompt_forward_word_vi(&chars, idx, separators); PromptEdit::Edited }
        "vi-bigw" => { b = len - prompt_forward_word_vi(&chars, idx, ""); PromptEdit::Edited }
        "vi-e" => { b = len - prompt_end_word(&chars, idx, separators); PromptEdit::Edited }
        "vi-bige" => { b = len - prompt_end_word(&chars, idx, ""); PromptEdit::Edited }
        "vi-bigb" => { b = len - prompt_backward_word(&chars, idx, ""); PromptEdit::Edited }
        _ => PromptEdit::Other,
    };
    *input = chars.into_iter().collect();
    *back = b;
    result
}

/// Whether `c` is a prompt word separator. tmux tests only a one byte, one
/// cell character against the list (status_prompt_in_list, status.c:974), so
/// a wide character or a control character is never one.
fn prompt_in_list(separators: &str, c: char) -> bool {
    (' '..='~').contains(&c) && separators.contains(c)
}

/// Whether `c` is a space to tmux's prompt: only ' ' (status_prompt_space,
/// status.c:983).
fn prompt_space(c: char) -> bool {
    c == ' '
}

/// Where M-f takes the cursor from character index `idx`: over any spaces,
/// then to the end of the word, a run of separators or of other characters
/// (status_prompt_forward_word with emacs keys, status.c:1320 to :1358).
fn prompt_forward_word(chars: &[char], idx: usize, separators: &str) -> usize {
    let size = chars.len();
    let mut idx = idx.min(size);
    while idx != size && prompt_space(chars[idx]) {
        idx += 1;
    }
    if idx == size {
        return idx;
    }
    let word_is_separators = prompt_in_list(separators, chars[idx]) && !prompt_space(chars[idx]);
    loop {
        idx += 1;
        if idx == size || prompt_space(chars[idx]) || word_is_separators != prompt_in_list(separators, chars[idx]) {
            return idx;
        }
    }
}

/// Where vi's w goes from character index `idx`: to the end of the word as
/// M-f does, then on over the spaces to the start of the next word
/// (prompt_forward_word with vi set, prompt.c:1066 to :1104 at tag 3.8).
fn prompt_forward_word_vi(chars: &[char], idx: usize, separators: &str) -> usize {
    let size = chars.len();
    let mut idx = idx.min(size);
    if idx == size {
        return idx;
    }
    let word_is_separators = prompt_in_list(separators, chars[idx]) && !prompt_space(chars[idx]);
    loop {
        idx += 1;
        if idx == size {
            return idx;
        }
        if prompt_space(chars[idx]) {
            while idx != size && prompt_space(chars[idx]) {
                idx += 1;
            }
            return idx;
        }
        if word_is_separators != prompt_in_list(separators, chars[idx]) {
            return idx;
        }
    }
}

/// Where vi's e goes from character index `idx`: the last character of the
/// next word end after the cursor (prompt_end_word, prompt.c:1108 to :1140).
fn prompt_end_word(chars: &[char], idx: usize, separators: &str) -> usize {
    let size = chars.len();
    let mut idx = idx.min(size);
    if idx == size {
        return idx;
    }
    loop {
        idx += 1;
        if idx == size {
            return idx;
        }
        if !prompt_space(chars[idx]) {
            break;
        }
    }
    let word_is_separators = prompt_in_list(separators, chars[idx]);
    loop {
        idx += 1;
        if idx == size || prompt_space(chars[idx]) || word_is_separators != prompt_in_list(separators, chars[idx]) {
            break;
        }
    }
    idx - 1
}

/// Where M-b, and the start of what C-w cuts, is from character index `idx`:
/// back over any spaces, then to the start of the word
/// (status_prompt_backward_word, status.c:1399 to :1425).
fn prompt_backward_word(chars: &[char], idx: usize, separators: &str) -> usize {
    let mut idx = idx.min(chars.len());
    while idx != 0 {
        idx -= 1;
        if !prompt_space(chars[idx]) {
            break;
        }
    }
    let Some(&first) = chars.get(idx) else { return idx };
    let word_is_separators = prompt_in_list(separators, first);
    while idx != 0 {
        idx -= 1;
        if prompt_space(chars[idx]) || word_is_separators != prompt_in_list(separators, chars[idx]) {
            return idx + 1;
        }
    }
    idx
}

/// The part of a paste buffer that C-y puts into a prompt: everything before
/// the first control character or DEL, so only the first line of a buffer
/// that has several. tmux stops at the same bytes (status.c:1215).
pub fn prompt_paste_line(text: &str) -> &str {
    let end = text
        .char_indices()
        .find(|&(_, c)| (c as u32) < 0x20 || c == '\u{7f}')
        .map_or(text.len(), |(i, _)| i);
    &text[..end]
}

/// Insert typed text at a copy-mode prompt's cursor.
pub fn prompt_insert(input: &mut String, back: usize, text: &str) {
    let len = input.chars().count();
    let idx = len - back.min(len);
    let at = input.char_indices().nth(idx).map_or(input.len(), |(i, _)| i);
    input.insert_str(at, text);
}

/// Step through the search history the way tmux's prompt does: Up goes to
/// older entries and stops at the oldest, Down goes back towards the newest
/// and then to an empty line. Returns the text to show, or None when there is
/// nothing to move to.
pub fn search_history_step(history: &[String], pos: &mut Option<usize>, up: bool) -> Option<String> {
    if history.is_empty() {
        return None;
    }
    if up {
        let next = match *pos { None => history.len() - 1, Some(p) => p.saturating_sub(1) };
        *pos = Some(next);
        Some(history[next].clone())
    } else {
        match *pos {
            None => None,
            Some(p) if p + 1 < history.len() => {
                *pos = Some(p + 1);
                Some(history[p + 1].clone())
            }
            Some(_) => {
                *pos = None;
                Some(String::new())
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_prompt.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests-rs/test_prompt_callers.rs"]
mod tests_callers;
