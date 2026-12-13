use std::io::{self, Write};
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use portable_pty::native_pty_system;
use ratatui::prelude::*;

use crate::types::{AppState, Mode, FocusDir, LayoutKind, Node, Pane};
use crate::tree::{active_pane_mut, compute_rects, path_exists};
use crate::pane::{create_window, split_active};
use crate::commands::{execute_action, execute_command_prompt, execute_command_string};
use crate::config::normalize_key_for_binding;
use crate::copy_mode::{enter_copy_mode, exit_copy_mode, switch_with_copy_save, move_copy_cursor,
    scroll_copy_up, scroll_copy_down, paste_latest, yank_selection,
    search_copy_mode, search_next, search_prev, scroll_to_top, scroll_to_bottom};
use crate::layout::{cycle_top_layout, apply_layout};
use crate::window_ops::{toggle_zoom, swap_pane, break_pane_to_window};

/// Refresh the status-bar prompt shown while the user is typing in copy-mode
/// search (#335). Without this the screen looks frozen because the search
/// input is otherwise invisible.
fn refresh_search_prompt(app: &mut AppState) {
    if let Mode::CopySearch { ref input, .. } = app.mode {
        // A prompt that has just opened is empty: its cursor is at the end
        // whatever an earlier prompt left behind.
        if input.is_empty() {
            app.copy_prompt_back = 0;
        }
        if let Some(prompt) = crate::copy_mode::copy_prompt_text(&app.mode) {
            // display-time = 0 keeps the message sticky until cleared.
            app.status_message = Some((prompt, Instant::now(), Some(0)));
        }
    }
}

/// Refresh the status-bar prompt shown while the user is typing a line number
/// for copy-mode goto-line. tmux reaches the same prompt through
/// `command-prompt -p'(goto line)'` (key-bindings.c:608); copy mode lives in
/// the server here and the command prompt lives in the client, so the prompt
/// is the search prompt's twin rather than a command prompt.
fn refresh_goto_prompt(app: &mut AppState) {
    if let Mode::CopyGoto { ref input } = app.mode {
        if input.is_empty() {
            app.copy_prompt_back = 0;
        }
        if let Some(prompt) = crate::copy_mode::copy_prompt_text(&app.mode) {
            // display-time = 0 keeps the message sticky until cleared.
            app.status_message = Some((prompt, Instant::now(), Some(0)));
        }
    }
}

/// Open the search prompt on a pane that is already in copy mode. A new
/// prompt starts with nothing for C-y to take back from an earlier C-w.
fn open_search_prompt(app: &mut AppState, forward: bool) {
    app.mode = Mode::CopySearch { input: String::new(), forward };
    app.prompt_saved = None;
    refresh_search_prompt(app);
}

/// Open the goto-line prompt on a pane that is already in copy mode.
fn open_goto_prompt(app: &mut AppState) {
    app.mode = Mode::CopyGoto { input: String::new() };
    app.prompt_saved = None;
    refresh_goto_prompt(app);
}

/// Leave a copy-mode prompt and take its sticky status message with it.
fn close_copy_prompt(app: &mut AppState) {
    app.mode = Mode::CopyMode;
    app.status_message = None;
    app.copy_prompt_back = 0;
    app.copy_search_history_pos = None;
}

/// Look up a copy-mode key binding for `key`, honouring `mode-keys`.
///
/// The table name selection matches tmux: `mode-keys vi` uses `copy-mode-vi`,
/// anything else uses `copy-mode`.
pub fn copy_mode_binding(app: &AppState, key: (KeyCode, KeyModifiers)) -> Option<crate::types::Action> {
    let table_name = if app.mode_keys == "vi" { "copy-mode-vi" } else { "copy-mode" };
    let key_tuple = normalize_key_for_binding(key);
    app.key_tables
        .get(table_name)?
        .iter()
        .find(|b| b.key == key_tuple)
        .map(|b| b.action.clone())
}

/// Run a resolved copy-mode binding.
///
/// Returns `true` when the binding was handled and the caller must NOT fall
/// through to the built-in copy-mode key handling.
///
/// `send-keys -X <cmd>` is by far the most common action in these tables (it is
/// how tmux-yank and every copy-mode rebind is written), and its implementation
/// lives in the server loop's own `CtrlReq::SendKeysX` arm. Since this function
/// is itself called from the loop, it queues the request rather than trying to
/// re-enter that arm — see `AppState::control_tx`. Everything else goes through
/// the normal action executor.
pub fn run_copy_mode_binding(app: &mut AppState, action: &crate::types::Action) -> bool {
    use crate::types::Action;
    if let Action::Command(cmd) = action {
        let parts = crate::commands::parse_command_line(cmd);
        if let Some((name, count)) = send_keys_x_request(&parts) {
            let count = count.unwrap_or(1);
            if let Some(tx) = app.control_tx.as_ref() {
                let req = if count > 1 {
                    crate::types::CtrlReq::SendKeysXRun { cmd: name, count, resp: None }
                } else {
                    crate::types::CtrlReq::SendKeysX(name)
                };
                let _ = tx.send(req);
                return true;
            }
            // No sender: fall through to the built-ins rather than silently
            // swallowing the key.
            return false;
        }
        if is_send_keys_x(&parts) {
            // Nothing after -X: fall through to the built-ins.
            return false;
        }
    }
    crate::commands::execute_action(app, action).is_ok()
}

fn is_send_keys_x(parts: &[String]) -> bool {
    matches!(parts.first().map(|s| s.as_str()), Some("send-keys") | Some("send"))
        && parts.iter().any(|p| p == "-X")
}

/// The copy mode command and repeat count of a `send-keys -X` command line, or
/// `None` when the line is not one (or names no command).
///
/// Mirrors the TCP dispatcher's `has_x` arm: tokens with their quote grouping
/// already stripped, flags dropped, joined with spaces. The `SendKeysX` arm
/// hands everything after the copy-mode command name to `pwsh -Command`
/// verbatim, so a quote character that survives to this point turns the pipe
/// command into a string literal pwsh evaluates and discards.
///
/// Flags end at `--` or at the command name, as in tmux's `args_parse_flags`
/// (arguments.c:207), so an argument of the command that begins with `-` (a
/// search for `-x`, typed into a prompt) is kept.
fn send_keys_x_request(parts: &[String]) -> Option<(String, Option<usize>)> {
    if !is_send_keys_x(parts) {
        return None;
    }
    let mut rest: Vec<&str> = Vec::new();
    let mut count: Option<usize> = None;
    // The copy mode command's own arguments are parsed again with that
    // command's template (window-copy.c:3838), so `--` after the command name
    // ends ITS flags: `send -X goto-line -- '%%'` is tmux's own binding.
    let mut args_done = false;
    let mut iter = parts.iter().skip(1);
    while let Some(p) = iter.next() {
        if args_done {
            rest.push(p);
            continue;
        }
        match p.as_str() {
            "--" => { if !rest.is_empty() { args_done = true; } }
            "-t" if rest.is_empty() => { iter.next(); }
            // `send-keys -X -N 5 scroll-up` (tmux's own WheelUpPane
            // binding) repeats the command, as it does from the CLI.
            "-N" if rest.is_empty() => {
                count = Some(iter.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(1).max(1));
            }
            s if s.starts_with('-') => {}
            s => rest.push(s),
        }
    }
    if rest.is_empty() {
        return None;
    }
    Some((rest.join(" "), count))
}

/// Run the command a copy mode `command-prompt` built, against the pane that is
/// still in copy mode (cmd-command-prompt.c:238 runs it with the prompt's own
/// target state).
///
/// `send-keys -X` runs the copy mode command directly: this is called from the
/// server loop while it handles the key that accepted the prompt, so there is
/// no request to queue behind. `send-keys -N <n>` with no key sets the repeat
/// count of the next copy mode command, which is what cmd-send-keys.c:191 to
/// :196 does with `wme->prefix` and how tmux's own digit keys are written.
/// Anything else goes through the ordinary command executor.
pub fn run_copy_mode_command_line(app: &mut AppState, cmd: &str) {
    let parts = crate::commands::parse_command_line(cmd);
    if let Some((name, count)) = send_keys_x_request(&parts) {
        // A count typed before the key that opened the prompt is spent by
        // the command the prompt runs, as tmux spends `wme->prefix` on the
        // next copy mode command (window-copy.c window_copy_command).
        let count = count.or_else(|| app.copy_count.take()).unwrap_or(1);
        let _ = crate::server::run_send_keys_x(app, &name, count);
        return;
    }
    if matches!(parts.first().map(|s| s.as_str()), Some("send-keys") | Some("send")) {
        let mut count: Option<usize> = None;
        let mut keys = 0;
        let mut it = parts.iter().skip(1);
        while let Some(p) = it.next() {
            match p.as_str() {
                "-N" => { count = it.next().and_then(|n| n.parse::<usize>().ok()); }
                "-t" => { it.next(); }
                s if s.starts_with('-') && s.len() > 1 => {}
                _ => keys += 1,
            }
        }
        if keys == 0 {
            if let Some(n) = count.filter(|n| *n >= 1) {
                if app.mode.in_copy() {
                    app.copy_count = Some(n);
                }
                return;
            }
        }
    }
    let _ = crate::commands::execute_command_string(app, cmd);
}

/// **This function has no production callers.** Unit tests still invoke it
/// directly to exercise legacy prompt and key semantics.
///
/// It is the input dispatcher from the pre-server, single-process architecture.
/// The live path is client -> TCP -> `CtrlReq::SendText` / `SendKey` ->
/// `send_text_to_active` / `send_key_to_active`; none of it comes through here.
///
/// Key-table lookups and `switch-client -T <table>` state below are test-only
/// unless the same behavior exists in the live handlers.
///
/// One key at the server side command prompt, through the shared prompt
/// editor (`copy_mode::prompt_edit`), the one the copy mode prompts and the
/// client's overlays use.
///
/// The editor counts the cursor in characters from the END of the line, while
/// this prompt keeps a byte index, so the two are converted around the call.
/// The walk to the byte offset is the one the client's overlays do when they
/// draw. Counting in characters is also what makes the prompt UTF-8 safe: the
/// arms this replaces moved the byte index by one per character and then
/// indexed the line with it, so a multi byte character left the index inside a
/// character.
fn command_prompt_edit(
    input: &mut String,
    cursor: &mut usize,
    saved: &mut Option<String>,
    separators: &str,
    key: &str,
    top_buffer: impl FnOnce() -> Option<String>,
) -> crate::copy_mode::PromptEdit {
    // Counted without slicing, because an index left inside a character by the
    // old arms would panic on a slice.
    let mut back = input.char_indices().filter(|(i, _)| *i >= *cursor).count();
    let result = crate::copy_mode::prompt_edit(input, &mut back, saved, separators, key, top_buffer);
    let total = input.chars().count();
    let idx = total - back.min(total);
    *cursor = input
        .char_indices()
        .nth(idx)
        .map_or(input.len(), |(i, _)| i);
    result
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> io::Result<bool> {
    // Fold NUL onto C-Space up front, for the same reason as the client input
    // loop: the raw `is_prefix` tuple comparisons below must see C-Space when
    // the terminal delivered a NUL (issue #504).
    let key = {
        let folded = crate::config::fold_nul_to_ctrl_space((key.code, key.modifiers));
        KeyEvent { code: folded.0, modifiers: folded.1, ..key }
    };
    match app.mode {
        Mode::Passthrough => {
            // Check switch-client -T key table first
            if let Some(table_name) = app.current_key_table.take() {
                let key_tuple = normalize_key_for_binding((key.code, key.modifiers));
                if let Some(bind) = app.key_tables.get(&table_name)
                    .and_then(|t| t.iter().find(|b| b.key == key_tuple))
                    .cloned()
                {
                    return execute_action(app, &bind.action);
                }
                // Key not found in table — fall through to normal dispatch
            }
            // The raw 0x02 alias belongs to C-b, so it must not survive
            // `set prefix C-a` or `set prefix None` (#802).
            let is_prefix = app.prefix_key.map_or(false, |p| (key.code, key.modifiers) == p
                    || (p == (KeyCode::Char('b'), KeyModifiers::CONTROL)
                        && matches!(key.code, KeyCode::Char(c) if c == '\u{0002}')))
                || app.prefix2_key.map_or(false, |p2| (key.code, key.modifiers) == p2);
            if is_prefix {
                app.mode = Mode::Prefix { armed_at: Instant::now() };
                app.prefix_repeating = false;
                return Ok(false);
            }
            // Check the default key table (bind-key -n / -T root, or the
            // session's `key-table` when set: tmux looks keys up there and
            // passes an unbound one to the pane without trying root).
            let key_tuple = normalize_key_for_binding((key.code, key.modifiers));
            let default_table = crate::server::helpers::default_key_table(app).to_string();
            if let Some(bind) = app.key_tables.get(default_table.as_str()).and_then(|t| t.iter().find(|b| b.key == key_tuple)).cloned() {
                // Skip scroll-triggered copy mode entry when the option is
                // off so the key (PageUp) reaches the PTY instead (#284).
                let is_scroll_copy = matches!(&bind.action, crate::types::Action::Command(cmd) if crate::copy_mode::is_page_up_copy_mode_command(cmd));
                if is_scroll_copy && !app.scroll_enter_copy_mode {
                    forward_key_to_active(app, key)?;
                    return Ok(false);
                }
                return execute_action(app, &bind.action);
            }
            forward_key_to_active(app, key)?;
            Ok(false)
        }
        Mode::Prefix { armed_at } => {
            let elapsed = armed_at.elapsed().as_millis() as u64;

            // If we're in repeat mode and the repeat window has expired,
            // exit prefix and forward the key to the active pane (tmux parity).
            if app.prefix_repeating && elapsed >= app.repeat_time_ms {
                app.mode = Mode::Passthrough;
                app.prefix_repeating = false;
                forward_key_to_active(app, key)?;
                return Ok(false);
            }
            
            let key_tuple = normalize_key_for_binding((key.code, key.modifiers));
            if let Some(bind) = app.key_tables.get("prefix").and_then(|t| t.iter().find(|b| b.key == key_tuple)).cloned() {
                if bind.repeat {
                    // Stay in prefix mode for repeat-time window
                    app.mode = Mode::Prefix { armed_at: Instant::now() };
                    app.prefix_repeating = true;
                } else {
                    app.mode = Mode::Passthrough;
                    app.prefix_repeating = false;
                }
                return execute_action(app, &bind.action);
            }
            
            let handled = match key.code {
                // Alt+Arrow: resize pane by 5 (must be before plain arrows)
                KeyCode::Up if key.modifiers.contains(KeyModifiers::ALT) => {
                    crate::window_ops::resize_pane_vertical(app, -5); true
                }
                KeyCode::Down if key.modifiers.contains(KeyModifiers::ALT) => {
                    crate::window_ops::resize_pane_vertical(app, 5); true
                }
                KeyCode::Left if key.modifiers.contains(KeyModifiers::ALT) => {
                    crate::window_ops::resize_pane_horizontal(app, -5); true
                }
                KeyCode::Right if key.modifiers.contains(KeyModifiers::ALT) => {
                    crate::window_ops::resize_pane_horizontal(app, 5); true
                }
                // Ctrl+Arrow: resize pane by 1 (must be before plain arrows)
                KeyCode::Up if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    crate::window_ops::resize_pane_vertical(app, -1); true
                }
                KeyCode::Down if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    crate::window_ops::resize_pane_vertical(app, 1); true
                }
                KeyCode::Left if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    crate::window_ops::resize_pane_horizontal(app, -1); true
                }
                KeyCode::Right if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    crate::window_ops::resize_pane_horizontal(app, 1); true
                }
                KeyCode::Left => { switch_with_copy_save(app, |app| move_focus(app, FocusDir::Left)); true }
                KeyCode::Right => { switch_with_copy_save(app, |app| move_focus(app, FocusDir::Right)); true }
                KeyCode::Up => { switch_with_copy_save(app, |app| move_focus(app, FocusDir::Up)); true }
                KeyCode::Down => { switch_with_copy_save(app, |app| move_focus(app, FocusDir::Down)); true }
                KeyCode::Char(d) if d.is_ascii_digit() => {
                    let idx = d.to_digit(10).unwrap() as usize;
                    if let Some(internal_idx) = app.win_pos(idx) {
                        switch_with_copy_save(app, |app| {
                            app.last_window_idx = app.active_idx;
                            app.active_idx = internal_idx;
                        });
                    }
                    true
                }
                KeyCode::Char('c') => {
                    let pty_system = native_pty_system();
                    create_window(&*pty_system, app, None, None, false)?;
                    true
                }
                KeyCode::Char('n') => {
                    if !app.windows.is_empty() {
                        switch_with_copy_save(app, |app| {
                            app.last_window_idx = app.active_idx;
                            app.active_idx = (app.active_idx + 1) % app.windows.len();
                        });
                    }
                    true
                }
                KeyCode::Char('p') => {
                    if !app.windows.is_empty() {
                        switch_with_copy_save(app, |app| {
                            app.last_window_idx = app.active_idx;
                            app.active_idx = (app.active_idx + app.windows.len() - 1) % app.windows.len();
                        });
                    }
                    true
                }
                KeyCode::Char('%') => {
                    split_active(app, LayoutKind::Horizontal)?;
                    true
                }
                KeyCode::Char('"') => {
                    split_active(app, LayoutKind::Vertical)?;
                    true
                }
                KeyCode::Char('x') => {
                    app.mode = Mode::ConfirmMode {
                        prompt: "kill-pane? (y/n)".into(),
                        command: "kill-pane".into(),
                        input: String::new(),
                        key: 'y',
                        default_yes: false,
                    };
                    true
                }
                KeyCode::Char('d') => {
                    return Ok(true);
                }
                KeyCode::Char('w') => {
                    let tree = crate::commands::build_choose_tree(app);
                    let selected = tree.iter().position(|e| e.is_current_session && e.is_active_window && !e.is_session_header).unwrap_or(0);
                    app.mode = Mode::WindowChooser { selected, tree };
                    true
                }
                KeyCode::Char(',') => { app.mode = Mode::RenamePrompt { input: String::new() }; true }
                KeyCode::Char('\'') => { app.mode = Mode::WindowIndexPrompt { input: String::new() }; true }
                KeyCode::Char(' ') => { cycle_top_layout(app); true }
                KeyCode::Char('[') => { enter_copy_mode(app); true }
                KeyCode::Char(']') => { paste_latest(app)?; app.mode = Mode::Passthrough; true }
                KeyCode::Char(':') => {
                    app.command_vi_normal = false;
                    app.prompt_saved = None;
                    app.mode = Mode::CommandPrompt { input: String::new(), cursor: 0 };
                    true
                }
                KeyCode::Char('q') => {
                    let win = &app.windows[app.active_idx];
                    let mut rects: Vec<(Vec<usize>, Rect)> = Vec::new();
                    compute_rects(&win.root, app.last_window_area, &mut rects);
                    app.display_map.clear();
                    for (i, (path, _)) in rects.into_iter().enumerate() {
                        if i >= 10 { break; }
                        let digit = (i + app.pane_base_index_of(app.active_idx)) % 10;
                        app.display_map.push((digit, path));
                    }
                    app.mode = Mode::PaneChooser { opened_at: Instant::now() };
                    true
                }
                // --- zoom pane (z) ---
                KeyCode::Char('z') => { toggle_zoom(app); true }
                // --- next pane (o) ---
                KeyCode::Char('o') => {
                    switch_with_copy_save(app, |app| {
                        let win = &app.windows[app.active_idx];
                        let mut rects: Vec<(Vec<usize>, Rect)> = Vec::new();
                        compute_rects(&win.root, app.last_window_area, &mut rects);
                        if let Some(cur) = rects.iter().position(|r| r.0 == win.active_path) {
                            let next = (cur + 1) % rects.len();
                            let new_path = rects[next].0.clone();
                            let win = &mut app.windows[app.active_idx];
                            app.last_pane_path = win.active_path.clone();
                            win.active_path = new_path;
                            // Update MRU
                            if let Some(pid) = crate::tree::get_active_pane_id(&win.root, &win.active_path) {
                                crate::tree::touch_mru(&mut win.pane_mru, pid);
                            }
                        }
                    });
                    true
                }
                // --- last pane (;) ---
                KeyCode::Char(';') => {
                    switch_with_copy_save(app, |app| {
                        let win = &mut app.windows[app.active_idx];
                        if !app.last_pane_path.is_empty() && path_exists(&win.root, &app.last_pane_path) {
                            let tmp = win.active_path.clone();
                            win.active_path = app.last_pane_path.clone();
                            app.last_pane_path = tmp;
                            // Update MRU
                            if let Some(pid) = crate::tree::get_active_pane_id(&win.root, &win.active_path) {
                                crate::tree::touch_mru(&mut win.pane_mru, pid);
                            }
                        }
                    });
                    true
                }
                // --- last window (l) ---
                KeyCode::Char('l') => {
                    if let Some(last) = app.last_window_pos() {
                        switch_with_copy_save(app, |app| {
                            let tmp = app.active_idx;
                            app.active_idx = last;
                            app.last_window_idx = tmp;
                        });
                    }
                    true
                }
                // --- swap pane up/left ({) ---
                KeyCode::Char('{') => { swap_pane(app, FocusDir::Up); true }
                // --- swap pane down/right (}) ---
                KeyCode::Char('}') => { swap_pane(app, FocusDir::Down); true }
                // --- break pane to new window (!) ---
                KeyCode::Char('!') => { break_pane_to_window(app); true }
                // --- kill window (&) with confirmation ---
                KeyCode::Char('&') => {
                    app.mode = Mode::ConfirmMode {
                        prompt: "kill-window? (y/n)".into(),
                        command: "kill-window".into(),
                        input: String::new(),
                        key: 'y',
                        default_yes: false,
                    };
                    true
                }
                // --- rename session ($) ---
                KeyCode::Char('$') => {
                    app.mode = Mode::RenameSessionPrompt { input: String::new() };
                    true
                }
                // --- Meta+1..5 preset layouts (like tmux) ---
                KeyCode::Char('1') if key.modifiers.contains(KeyModifiers::ALT) => {
                    let _ = apply_layout(app, "even-horizontal"); true
                }
                KeyCode::Char('2') if key.modifiers.contains(KeyModifiers::ALT) => {
                    let _ = apply_layout(app, "even-vertical"); true
                }
                KeyCode::Char('3') if key.modifiers.contains(KeyModifiers::ALT) => {
                    let _ = apply_layout(app, "main-horizontal"); true
                }
                KeyCode::Char('4') if key.modifiers.contains(KeyModifiers::ALT) => {
                    let _ = apply_layout(app, "main-vertical"); true
                }
                KeyCode::Char('5') if key.modifiers.contains(KeyModifiers::ALT) => {
                    let _ = apply_layout(app, "tiled"); true
                }
                // --- display pane info (i) ---
                KeyCode::Char('i') => {
                    // Display window/pane info in status bar (tmux prefix+i)
                    let win = &app.windows[app.active_idx];
                    let pane_count = crate::tree::count_panes(&win.root);
                    app.status_right = format!(
                        "#{} ({}) [{}x{}] panes:{}", 
                        app.active_idx, win.name,
                        app.last_window_area.width, app.last_window_area.height,
                        pane_count
                    );
                    true
                }
                // --- clock mode (t) ---
                KeyCode::Char('t') => {
                    app.mode = Mode::ClockMode;
                    true
                }
                // --- buffer chooser (=) ---
                KeyCode::Char('=') => {
                    app.mode = Mode::BufferChooser { selected: 0 };
                    true
                }
                _ => false,
            };

            if matches!(app.mode, Mode::Prefix { .. }) {
                // Arrow keys are repeatable by default (tmux binds them with -r)
                let is_repeatable = matches!(key.code,
                    KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right
                );
                if handled && is_repeatable {
                    // Stay in prefix mode for repeat-time window
                    app.mode = Mode::Prefix { armed_at: Instant::now() };
                    app.prefix_repeating = true;
                } else if !handled && elapsed < app.escape_time_ms {
                    // An unbound key this close behind the prefix is a piece
                    // of a burst, not a choice, so the prefix stays armed.
                    // tmux has no such window: an unbound key leaves the
                    // prefix table at once (server-client.c, "not found in
                    // key table"), and with the 10 ms default this is the same
                    // for anything a person types.  The live client resolves
                    // prefix keys itself (client.rs); this route serves the
                    // in-process handler.
                    return Ok(false);
                } else {
                    app.mode = Mode::Passthrough;
                    app.prefix_repeating = false;
                }
            }
            Ok(false)
        }
        Mode::CommandPrompt { .. } => {
            let vi_mode = app.builtin_text_options.get("status-keys").map(|v| v.as_str()) == Some("vi");

            // Vi normal mode handling
            if vi_mode && app.command_vi_normal {
                match key.code {
                    KeyCode::Esc => { app.command_vi_normal = false; app.mode = Mode::Passthrough; }
                    KeyCode::Enter => {
                        if let Mode::CommandPrompt { input, .. } = &app.mode {
                            if !input.is_empty() {
                                let cmd = input.clone();
                                app.command_history.push(cmd);
                                if app.command_history.len() > 100 { app.command_history.remove(0); }
                                app.command_history_idx = app.command_history.len();
                            }
                        }
                        app.command_vi_normal = false;
                        execute_command_prompt(app)?;
                    }
                    KeyCode::Char('h') | KeyCode::Left => {
                        if let Mode::CommandPrompt { cursor, .. } = &mut app.mode {
                            if *cursor > 0 { *cursor -= 1; }
                        }
                    }
                    KeyCode::Char('l') | KeyCode::Right => {
                        if let Mode::CommandPrompt { input, cursor } = &mut app.mode {
                            if *cursor < input.len() { *cursor += 1; }
                        }
                    }
                    KeyCode::Char('0') | KeyCode::Home => {
                        if let Mode::CommandPrompt { cursor, .. } = &mut app.mode {
                            *cursor = 0;
                        }
                    }
                    KeyCode::Char('$') | KeyCode::End => {
                        if let Mode::CommandPrompt { input, cursor } = &mut app.mode {
                            *cursor = input.len();
                        }
                    }
                    KeyCode::Char('b') => {
                        if let Mode::CommandPrompt { input, cursor } = &mut app.mode {
                            let mut pos = *cursor;
                            while pos > 0 && input.as_bytes().get(pos - 1) == Some(&b' ') { pos -= 1; }
                            while pos > 0 && input.as_bytes().get(pos - 1) != Some(&b' ') { pos -= 1; }
                            *cursor = pos;
                        }
                    }
                    KeyCode::Char('w') => {
                        if let Mode::CommandPrompt { input, cursor } = &mut app.mode {
                            let len = input.len();
                            let mut pos = *cursor;
                            while pos < len && input.as_bytes().get(pos) != Some(&b' ') { pos += 1; }
                            while pos < len && input.as_bytes().get(pos) == Some(&b' ') { pos += 1; }
                            *cursor = pos;
                        }
                    }
                    KeyCode::Char('x') | KeyCode::Delete => {
                        if let Mode::CommandPrompt { input, cursor } = &mut app.mode {
                            if *cursor < input.len() { input.remove(*cursor); }
                        }
                    }
                    KeyCode::Char('i') => { app.command_vi_normal = false; }
                    KeyCode::Char('a') => {
                        if let Mode::CommandPrompt { input, cursor } = &mut app.mode {
                            if *cursor < input.len() { *cursor += 1; }
                        }
                        app.command_vi_normal = false;
                    }
                    KeyCode::Char('A') => {
                        if let Mode::CommandPrompt { input, cursor } = &mut app.mode {
                            *cursor = input.len();
                        }
                        app.command_vi_normal = false;
                    }
                    KeyCode::Char('I') => {
                        if let Mode::CommandPrompt { cursor, .. } = &mut app.mode {
                            *cursor = 0;
                        }
                        app.command_vi_normal = false;
                    }
                    KeyCode::Up => {
                        if app.command_history_idx > 0 {
                            app.command_history_idx -= 1;
                            let cmd = app.command_history[app.command_history_idx].clone();
                            let len = cmd.len();
                            if let Mode::CommandPrompt { input, cursor } = &mut app.mode {
                                *input = cmd;
                                *cursor = len;
                            }
                        }
                    }
                    KeyCode::Down => {
                        if app.command_history_idx < app.command_history.len() {
                            app.command_history_idx += 1;
                            let cmd = if app.command_history_idx < app.command_history.len() {
                                app.command_history[app.command_history_idx].clone()
                            } else {
                                String::new()
                            };
                            let len = cmd.len();
                            if let Mode::CommandPrompt { input, cursor } = &mut app.mode {
                                *input = cmd;
                                *cursor = len;
                            }
                        }
                    }
                    _ => {}
                }
                return Ok(false);
            }

            // Emacs mode / vi insert mode
            match key.code {
                KeyCode::Esc => {
                    if vi_mode {
                        app.command_vi_normal = true;
                    } else {
                        app.mode = Mode::Passthrough;
                    }
                }
                KeyCode::Enter => {
                    // Save to history before executing
                    if let Mode::CommandPrompt { input, .. } = &app.mode {
                        if !input.is_empty() {
                            let cmd = input.clone();
                            app.command_history.push(cmd);
                            if app.command_history.len() > 100 { app.command_history.remove(0); }
                            app.command_history_idx = app.command_history.len();
                        }
                    }
                    execute_command_prompt(app)?;
                }
                // C-c and C-g cancel tmux's prompt the way Escape does
                // (`status.c:1671` to `:1674`), and C-[ IS Escape. They used to
                // be typed into the line as a bare letter, because the text arm
                // below carried no Ctrl guard.
                KeyCode::Char(c)
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && !crate::client::is_altgr_char(c, key.modifiers)
                        && matches!(c.to_ascii_lowercase(), 'c' | 'g' | '[') =>
                {
                    app.command_vi_normal = false;
                    app.mode = Mode::Passthrough;
                }
                // Text at the cursor. The byte index moves by the WIDTH of the
                // character: `*cursor += 1` left it inside a multi byte
                // character, and the Backspace that followed indexed the line
                // with it. AltGr is the exception to the Ctrl and Alt guard, as
                // it is in the client's overlays: Windows reports AltGr as
                // Ctrl+Alt, so `@` on a German layout arrives as Ctrl+Alt+@ and
                // is text. Any other Alt key goes to the editor, where M-f and
                // M-b move by word (status.c:1599, :1621).
                KeyCode::Char(c)
                    if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        || crate::client::is_altgr_char(c, key.modifiers) =>
                {
                    if let Mode::CommandPrompt { input, cursor } = &mut app.mode {
                        input.insert(*cursor, c);
                        *cursor += c.len_utf8();
                    }
                }
                // Every other key goes to the shared prompt editor, the one the
                // copy mode prompts and the client's overlays use, by its tmux
                // name. A key the editor has no use for stops here, which is
                // what tmux's prompt does with the keys it does not know
                // (`status.c:1704`).
                _ => {
                    let name = crate::config::format_key_binding(&(key.code, key.modifiers));
                    let mut recall = None;
                    if let Mode::CommandPrompt { input, cursor } = &mut app.mode {
                        let buffers = &app.paste_buffers;
                        match command_prompt_edit(input, cursor, &mut app.prompt_saved, &app.word_separators, &name,
                            || buffers.first().map(|b| b.data.clone())) {
                            crate::copy_mode::PromptEdit::HistoryUp => recall = Some(true),
                            crate::copy_mode::PromptEdit::HistoryDown => recall = Some(false),
                            _ => {}
                        }
                    }
                    // The history lives on `app`, so it is stepped outside the
                    // borrow above, the way the copy mode search prompt does it.
                    match recall {
                        Some(true) => {
                            if app.command_history_idx > 0 {
                                app.command_history_idx -= 1;
                                let cmd = app.command_history[app.command_history_idx].clone();
                                let len = cmd.len();
                                if let Mode::CommandPrompt { input, cursor } = &mut app.mode {
                                    *input = cmd;
                                    *cursor = len;
                                }
                            }
                        }
                        Some(false) => {
                            if app.command_history_idx < app.command_history.len() {
                                app.command_history_idx += 1;
                                let cmd = if app.command_history_idx < app.command_history.len() {
                                    app.command_history[app.command_history_idx].clone()
                                } else {
                                    String::new()
                                };
                                let len = cmd.len();
                                if let Mode::CommandPrompt { input, cursor } = &mut app.mode {
                                    *input = cmd;
                                    *cursor = len;
                                }
                            }
                        }
                        None => {}
                    }
                }
            }
            Ok(false)
        }
        Mode::WindowChooser { selected, ref tree } => {
            let tree_len = tree.len();
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => { app.mode = Mode::Passthrough; }
                KeyCode::Up | KeyCode::Char('k') => {
                    if selected > 0 { if let Mode::WindowChooser { selected: s, .. } = &mut app.mode { *s -= 1; } }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if selected + 1 < tree_len { if let Mode::WindowChooser { selected: s, .. } = &mut app.mode { *s += 1; } }
                }
                KeyCode::Enter => {
                    let previous = crate::program_status::focused_identity(app);
                    if let Mode::WindowChooser { selected: s, ref tree } = &app.mode {
                        let entry = &tree[*s];
                        if entry.is_current_session {
                            // Same session: switch window directly. window_index is a
                            // DISPLAY index (honors gaps); map it to a Vec position.
                            if let Some(wi) = entry.window_index {
                                if let Some(pos) = app.win_pos(wi) {
                                    app.last_window_idx = app.active_idx;
                                    app.active_idx = pos;
                                    if crate::program_status::focused_identity(app) != previous {
                                        crate::program_status::acknowledge_focused(app);
                                    }
                                }
                            }
                        } else {
                            // Different session: set env and trigger switch
                            std::env::set_var("PSMUX_SWITCH_TO", &entry.session_name);
                        }
                    }
                    app.mode = Mode::Passthrough;
                }
                KeyCode::Char(c) if c.is_ascii_digit() => {
                    // Quick-select by window number
                    let n = c.to_digit(10).unwrap_or(0) as usize;
                    if let Some(idx) = tree.iter().position(|e| !e.is_session_header && e.window_index == Some(n) && e.is_current_session) {
                        if let Mode::WindowChooser { selected: s, .. } = &mut app.mode { *s = idx; }
                    }
                }
                _ => {}
            }
            Ok(false)
        }
        Mode::WindowIndexPrompt { .. } => {
            match key.code {
                KeyCode::Esc => { app.mode = Mode::Passthrough; }
                KeyCode::Enter => {
                    if let Mode::WindowIndexPrompt { input } = &app.mode {
                        if let Ok(idx) = input.parse::<usize>() {
                            if let Some(internal_idx) = app.win_pos(idx) {
                                switch_with_copy_save(app, |app| {
                                    app.last_window_idx = app.active_idx;
                                    app.active_idx = internal_idx;
                                });
                            }
                        }
                    }
                    app.mode = Mode::Passthrough;
                }
                KeyCode::Backspace => { if let Mode::WindowIndexPrompt { input } = &mut app.mode { let _ = input.pop(); } }
                KeyCode::Char(c) if c.is_ascii_digit() => { if let Mode::WindowIndexPrompt { input } = &mut app.mode { input.push(c); } }
                _ => {}
            }
            Ok(false)
        }
        Mode::RenamePrompt { .. } => {
            match key.code {
                KeyCode::Esc => { app.mode = Mode::Passthrough; }
                KeyCode::Enter => {
                    if let Mode::RenamePrompt { input } = &mut app.mode {
                        // #647 (WIN-03): the rename prompt is another window
                        // name entry point, so it gets tmux's clean_name too.
                        let name = crate::util::clean_name(input);
                        app.mode = Mode::Passthrough;
                        // Update local state with bounds check
                        if app.active_idx < app.windows.len() {
                            app.windows[app.active_idx].name = name.clone();
                            app.windows[app.active_idx].manual_rename = true;
                        }
                        // Forward to server so external queries see the new name
                        if let Some(port) = app.control_port {
                            let _ = crate::session::send_control_to_port(port, &format!("rename-window {}\n", crate::util::quote_arg(&name)), &app.session_key);
                        }
                    }
                }
                KeyCode::Backspace => { if let Mode::RenamePrompt { input } = &mut app.mode { let _ = input.pop(); } }
                KeyCode::Char(c) => { if let Mode::RenamePrompt { input } = &mut app.mode { input.push(c); } }
                _ => {}
            }
            Ok(false)
        }
        Mode::RenameSessionPrompt { .. } => {
            match key.code {
                KeyCode::Esc => { app.mode = Mode::Passthrough; }
                KeyCode::Enter => {
                    if let Mode::RenameSessionPrompt { input } = &mut app.mode {
                        let name = input.clone();
                        app.mode = Mode::Passthrough;
                        // Update local state
                        app.session_name = name.clone();
                        // Forward to server so external queries see the new name
                        if let Some(port) = app.control_port {
                            let _ = crate::session::send_control_to_port(port, &format!("rename-session {}\n", crate::util::quote_arg(&name)), &app.session_key);
                        }
                    }
                }
                KeyCode::Backspace => { if let Mode::RenameSessionPrompt { input } = &mut app.mode { let _ = input.pop(); } }
                KeyCode::Char(c) => { if let Mode::RenameSessionPrompt { input } = &mut app.mode { input.push(c); } }
                _ => {}
            }
            Ok(false)
        }
        Mode::CopyMode => {
            // Check copy-mode key table for user bindings first (used by plugins like tmux-yank).
            // Shares its lookup with the LIVE dispatch path (send_key_to_active
            // / handle_copy_mode_char) rather than keeping a second copy — the
            // second copy is what let the live path go years without consulting
            // these tables at all.
            if let Some(action) = copy_mode_binding(app, (key.code, key.modifiers)) {
                if run_copy_mode_binding(app, &action) {
                    return Ok(false);
                }
            }
            // Handle register pending state (waiting for a-z after ")
            if app.copy_register_pending {
                app.copy_register_pending = false;
                if let KeyCode::Char(ch) = key.code {
                    if ch.is_ascii_lowercase() {
                        app.copy_register = Some(ch);
                    }
                }
                return Ok(false);
            }
            // Handle text-object pending state (waiting for w/W after a/i)
            if let Some(prefix) = app.copy_text_object_pending.take() {
                if let KeyCode::Char(ch) = key.code {
                    match (prefix, ch) {
                        (0, 'w') => { crate::copy_mode::select_a_word(app); }
                        (1, 'w') => { crate::copy_mode::select_inner_word(app); }
                        (0, 'W') => { crate::copy_mode::select_a_word_big(app); }
                        (1, 'W') => { crate::copy_mode::select_inner_word_big(app); }
                        _ => {}
                    }
                }
                return Ok(false);
            }
            // Handle find-char pending state (waiting for char after f/F/t/T)
            if let Some(pending) = app.copy_find_char_pending.take() {
                let n = app.copy_count.take().unwrap_or(1);
                if let KeyCode::Char(ch) = key.code {
                    match pending {
                        0 => { for _ in 0..n { crate::copy_mode::find_char_forward(app, ch); } }
                        1 => { for _ in 0..n { crate::copy_mode::find_char_backward(app, ch); } }
                        2 => { for _ in 0..n { crate::copy_mode::find_char_to_forward(app, ch); } }
                        3 => { for _ in 0..n { crate::copy_mode::find_char_to_backward(app, ch); } }
                        _ => {}
                    }
                }
                return Ok(false);
            }
            // Handle numeric prefix accumulation for copy-mode motions (vi-style)
            if let KeyCode::Char(d) = key.code {
                if d.is_ascii_digit() && !key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT) {
                    let digit = d.to_digit(10).unwrap() as usize;
                    if let Some(count) = app.copy_count {
                        // Accumulate: multiply by 10 and add digit (cap at 9999)
                        app.copy_count = Some((count * 10 + digit).min(9999));
                        return Ok(false);
                    } else if digit >= 1 {
                        // Start new count with 1-9
                        app.copy_count = Some(digit);
                        return Ok(false);
                    }
                    // digit == 0 with no existing count → fall through to line-start handler
                }
            }
            let copy_repeat = app.copy_count.take().unwrap_or(1);
            // A built-in key the user unbound does nothing, as in tmux.
            if crate::config::copy_mode_default_unbound(app, (key.code, key.modifiers)) {
                return Ok(false);
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Char(']') => {
                    exit_copy_mode(app);
                }
                KeyCode::Esc => { crate::copy_mode::escape_key(app); }
                // Ctrl+C exits copy mode (tmux parity, fixes #25)
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    exit_copy_mode(app);
                }
                // Ctrl+Up / Ctrl+Down scroll the viewport by one line and leave the
                // cursor where it is (tmux key-bindings.c:635/:636 for copy-mode and
                // :727/:728 for copy-mode-vi). These must come BEFORE the plain
                // Up/Down arms or the modifier would be ignored (#596).
                KeyCode::Up if key.modifiers.contains(KeyModifiers::CONTROL) => { for _ in 0..copy_repeat { scroll_copy_up(app, 1); } }
                KeyCode::Down if key.modifiers.contains(KeyModifiers::CONTROL) => { for _ in 0..copy_repeat { scroll_copy_down(app, 1); } }
                KeyCode::Left | KeyCode::Char('h') => { for _ in 0..copy_repeat { move_copy_cursor(app, -1, 0); } }
                KeyCode::Right | KeyCode::Char('l') => { for _ in 0..copy_repeat { move_copy_cursor(app, 1, 0); } }
                KeyCode::Up | KeyCode::Char('k') => { for _ in 0..copy_repeat { move_copy_cursor(app, 0, -1); } }
                KeyCode::Down | KeyCode::Char('j') => { for _ in 0..copy_repeat { move_copy_cursor(app, 0, 1); } }
                // Page scroll: C-b / PageUp = page up, C-f / PageDown = page down
                KeyCode::PageUp => { crate::copy_mode::page_scroll(app, true, false); }
                KeyCode::PageDown => { crate::copy_mode::page_scroll(app, false, false); }
                KeyCode::Char('b') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if app.mode_keys == "emacs" { move_copy_cursor(app, -1, 0); }
                    else { crate::copy_mode::page_scroll(app, true, false); }
                }
                KeyCode::Char('f') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if app.mode_keys == "emacs" { move_copy_cursor(app, 1, 0); }
                    else { crate::copy_mode::page_scroll(app, false, false); }
                }
                // Half-page scroll: C-u / C-d
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    crate::copy_mode::page_scroll(app, true, true);
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    crate::copy_mode::page_scroll(app, false, true);
                }
                // Emacs copy-mode keys (must be before unqualified char matches).
                // tmux binds C-p/C-n in the copy-mode table to cursor-up/cursor-down,
                // NOT to scrolling (key-bindings.c:571 and :572). The viewport only
                // moves when the cursor is already at the top or bottom edge, which
                // is what move_copy_cursor already does. This arm used to call
                // scroll_copy_up/down here while the live named-key path called
                // move_copy_cursor, so the two dispatchers disagreed (#596).
                KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => { move_copy_cursor(app, 0, 1); }
                KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => { move_copy_cursor(app, 0, -1); }
                KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => { crate::copy_mode::move_to_line_start(app); }
                // C-e and C-y are the one place the two tmux tables really disagree:
                // copy-mode binds C-e to end-of-line and leaves C-y unbound, while
                // copy-mode-vi binds C-e to scroll-down and C-y to scroll-up
                // (key-bindings.c:645 and :653). vi mode follows the vi table; `$`
                // is the vi way to reach the end of the line (#596).
                KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if app.mode_keys == "emacs" { crate::copy_mode::move_to_line_end(app); }
                    else { for _ in 0..copy_repeat { scroll_copy_down(app, 1); } }
                }
                KeyCode::Char('y') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if app.mode_keys != "emacs" { for _ in 0..copy_repeat { scroll_copy_up(app, 1); } }
                }
                KeyCode::Char('v') if key.modifiers.contains(KeyModifiers::ALT) => { crate::copy_mode::page_scroll(app, true, false); }
                KeyCode::Char('f') if key.modifiers.contains(KeyModifiers::ALT) => { crate::copy_mode::move_word_forward(app); }
                KeyCode::Char('b') if key.modifiers.contains(KeyModifiers::ALT) => { crate::copy_mode::move_word_backward(app); }
                KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::ALT) => { yank_selection(app)?; exit_copy_mode(app); }
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    open_search_prompt(app, true);
                }
                KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    open_search_prompt(app, false);
                }
                KeyCode::Char('g') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    exit_copy_mode(app);
                }
                // history-top/bottom are the vi spellings in tmux
                // (key-bindings.c: copy-mode-vi owns g/G); the emacs table
                // spells them M-< / M->.  Leaving g/G ungated threw the view
                // to the very top of the scrollback whenever a bare `g`
                // arrived while the pane was in copy mode — which is easy to
                // hit on a phone, where a thumb swipe is a wheel event that
                // enters copy mode, and the next typed prompt letter is a `g`.
                KeyCode::Char('g') if app.mode_keys != "emacs" => { scroll_to_top(app); }
                KeyCode::Char('G') if app.mode_keys != "emacs" => { scroll_to_bottom(app); }
                KeyCode::Char('<') if key.modifiers.contains(KeyModifiers::ALT) => { scroll_to_top(app); }
                KeyCode::Char('>') if key.modifiers.contains(KeyModifiers::ALT) => { scroll_to_bottom(app); }
                // Word motions: w = next word, b = prev word, e = end of word
                KeyCode::Char('w') => { for _ in 0..copy_repeat { crate::copy_mode::move_word_forward(app); } }
                KeyCode::Char('b') => { for _ in 0..copy_repeat { crate::copy_mode::move_word_backward(app); } }
                KeyCode::Char('e') => { for _ in 0..copy_repeat { crate::copy_mode::move_word_end(app); } }
                // WORD motions: W = next WORD, B = prev WORD, E = end WORD
                KeyCode::Char('W') => { for _ in 0..copy_repeat { crate::copy_mode::move_word_forward_big(app); } }
                KeyCode::Char('B') => { for _ in 0..copy_repeat { crate::copy_mode::move_word_backward_big(app); } }
                KeyCode::Char('E') => { for _ in 0..copy_repeat { crate::copy_mode::move_word_end_big(app); } }
                // Shift+J / Shift+K scroll one line, cursor untouched. tmux binds
                // these only in copy-mode-vi (key-bindings.c:680 and :681), so they
                // stay vi only here too (#596).
                KeyCode::Char('J') if app.mode_keys != "emacs" => { for _ in 0..copy_repeat { scroll_copy_down(app, 1); } }
                KeyCode::Char('K') if app.mode_keys != "emacs" => { for _ in 0..copy_repeat { scroll_copy_up(app, 1); } }
                // Screen position: H = top, M = middle, L = bottom
                KeyCode::Char('H') => { crate::copy_mode::move_to_screen_top(app); }
                KeyCode::Char('M') => { crate::copy_mode::move_to_screen_middle(app); }
                KeyCode::Char('L') => { crate::copy_mode::move_to_screen_bottom(app); }
                // Find char: f/F/t/T — sets pending state for next char
                KeyCode::Char('f') => { app.copy_find_char_pending = Some(0); app.copy_count = Some(copy_repeat); }
                KeyCode::Char('F') => { app.copy_find_char_pending = Some(1); app.copy_count = Some(copy_repeat); }
                KeyCode::Char('t') => { app.copy_find_char_pending = Some(2); app.copy_count = Some(copy_repeat); }
                KeyCode::Char('T') => { app.copy_find_char_pending = Some(3); app.copy_count = Some(copy_repeat); }
                // D = copy from cursor to end of line
                KeyCode::Char('D') => { crate::copy_mode::copy_end_of_line(app)?; exit_copy_mode(app); }
                // Bracket matching: % = jump to matching bracket/paren/brace
                KeyCode::Char('%') => { crate::copy_mode::move_matching_bracket(app); }
                // Paragraph jump: { = previous paragraph, } = next paragraph
                KeyCode::Char('{') => { for _ in 0..copy_repeat { crate::copy_mode::move_prev_paragraph(app); } }
                KeyCode::Char('}') => { for _ in 0..copy_repeat { crate::copy_mode::move_next_paragraph(app); } }
                // Centre the cursor line in the pane: z = scroll-middle
                KeyCode::Char('z') => { crate::copy_mode::scroll_middle(app); }
                // Mark, jump repeat (#498) and the one shot refresh-from-pane (#694).
                // M-x must stay above the bare Char('x') matches, like the
                // other ALT-qualified arms in this table.
                KeyCode::Char('x') if key.modifiers.contains(KeyModifiers::ALT) => { crate::copy_mode::jump_to_mark(app); }
                KeyCode::Char('X') => { crate::copy_mode::set_mark(app); }
                KeyCode::Char(';') => { for _ in 0..copy_repeat { crate::copy_mode::jump_again(app); } }
                KeyCode::Char(',') => { for _ in 0..copy_repeat { crate::copy_mode::jump_reverse(app); } }
                KeyCode::Char('r') => { crate::copy_mode::refresh_from_pane(app); }
                KeyCode::Char('P') => { crate::copy_mode::toggle_position(app); }
                // Line motions: 0 = start, $ = end, ^ = first non-blank
                KeyCode::Char('0') => { crate::copy_mode::move_to_line_start(app); }
                KeyCode::Char('$') => { crate::copy_mode::move_to_line_end(app); }
                KeyCode::Char('^') => { crate::copy_mode::move_to_first_nonblank(app); }
                KeyCode::Home => { crate::copy_mode::move_to_line_start(app); }
                KeyCode::End => { crate::copy_mode::move_to_line_end(app); }
                KeyCode::Char('v') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    // vi: toggle rectangle selection (key-bindings.c:652),
                    // emacs: page down (key-bindings.c:575).  A toggle, not a
                    // one way switch: tmux runs the same rectangle-toggle
                    // command the `v` key and the `-X` verb run.
                    if app.mode_keys == "emacs" {
                        crate::copy_mode::page_scroll(app, false, false);
                    } else {
                        crate::copy_mode::toggle_rectangle(app);
                    }
                }
                KeyCode::Char('v') => {
                    // tmux parity #62: rectangle-toggle (not begin-selection)
                    crate::copy_mode::toggle_rectangle(app);
                }
                KeyCode::Char('V') => { crate::copy_mode::select_line(app); }
                KeyCode::Char('o') => {
                    // Swap cursor and anchor. Only the drawn cursor moves, so
                    // the frame has to be asked for (tmux redraws in
                    // window_copy_other_end).
                    if let (Some(a), Some(p)) = (app.copy_anchor, app.copy_pos) {
                        app.copy_anchor = Some(p);
                        app.copy_anchor_scroll_offset = app.copy_scroll_offset;
                        app.copy_pos = Some(a);
                        app.copy_needs_redraw = true;
                    }
                }
                KeyCode::Char('A') => {
                    // Append to buffer (yank + append to buffer 0)
                    if let (Some(_), Some(_)) = (app.copy_anchor, app.copy_pos) {
                        // Save current buffer 0
                        let prev = app.paste_buffers.first().map(|b| b.name.clone());
                        yank_selection(app)?;
                        // The new yank goes onto the end of the old top buffer.
                        app.paste_append_new_top_to(prev);
                        exit_copy_mode(app);
                    }
                }
                // Space = begin selection (vi mode), Enter = copy-selection-and-cancel
                KeyCode::Char(' ') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    crate::copy_mode::begin_selection(app);
                }
                KeyCode::Enter => {
                    // Copy selection and exit copy mode (vi Enter)
                    if app.copy_anchor.is_some() {
                        yank_selection(app)?;
                    }
                    exit_copy_mode(app);
                }
                KeyCode::Char('y') => { yank_selection(app)?; exit_copy_mode(app); }
                // --- copy-mode search ---
                KeyCode::Char('/') => {
                    open_search_prompt(app, true);
                }
                KeyCode::Char('?') => {
                    open_search_prompt(app, false);
                }
                // --- copy-mode goto line ---
                KeyCode::Char(':') if app.mode_keys != "emacs" => { open_goto_prompt(app); }
                KeyCode::Char('n') => { search_next(app); }
                KeyCode::Char('N') => { search_prev(app); }
                KeyCode::Char(' ') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    // Set mark (anchor)
                    if let Some((r, c)) = crate::copy_mode::get_copy_pos(app) {
                        app.copy_anchor = Some((r, c));
                        app.copy_anchor_scroll_offset = app.copy_scroll_offset;
                        app.copy_pos = Some((r, c));
                    }
                }
                // Named register prefix: " then a-z
                KeyCode::Char('"') => { app.copy_register_pending = true; }
                // Text-object prefixes: a/i then w/W
                KeyCode::Char('a') if !key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT) => {
                    app.copy_text_object_pending = Some(0);
                }
                KeyCode::Char('i') if !key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT) => {
                    app.copy_text_object_pending = Some(1);
                }
                _ => {}
            }
            Ok(false)
        }
        Mode::CopySearch { .. } => {
            match key.code {
                KeyCode::Esc => {
                    // Cancel search, return to copy mode
                    app.mode = Mode::CopyMode;
                    app.status_message = None;
                }
                KeyCode::Enter => {
                    // Execute search
                    if let Mode::CopySearch { ref input, forward } = app.mode {
                        let query = input.clone();
                        let fwd = forward;
                        app.copy_search_query = query.clone();
                        app.copy_search_forward = fwd;
                        // search_copy_mode already parks the cursor on the
                        // first match, scrolling the viewport when that match
                        // sits in the scrollback history (#612).
                        search_copy_mode(app, &query, fwd);
                    }
                    app.mode = Mode::CopyMode;
                    app.status_message = None;
                }
                KeyCode::Backspace => {
                    if let Mode::CopySearch { ref mut input, .. } = app.mode { let _ = input.pop(); }
                    refresh_search_prompt(app);
                }
                KeyCode::Char(c) => {
                    if let Mode::CopySearch { ref mut input, .. } = app.mode { input.push(c); }
                    refresh_search_prompt(app);
                }
                _ => {}
            }
            Ok(false)
        }
        Mode::CopyCommandPrompt(_) => {
            use crate::copy_prompt::{feed, Fed, PromptKey};
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            let named;
            let pk = match key.code {
                KeyCode::Enter => PromptKey::Enter,
                KeyCode::Esc => PromptKey::Escape,
                KeyCode::Backspace => PromptKey::Backspace,
                KeyCode::Char(c) if ctrl => { named = format!("C-{}", c.to_ascii_lowercase()); PromptKey::Named(&named) }
                KeyCode::Char(c) => PromptKey::Char(c),
                KeyCode::Left => PromptKey::Named("left"),
                KeyCode::Right => PromptKey::Named("right"),
                KeyCode::Home => PromptKey::Named("home"),
                KeyCode::End => PromptKey::Named("end"),
                KeyCode::Delete => PromptKey::Named("delete"),
                KeyCode::Up => PromptKey::Named("up"),
                KeyCode::Down => PromptKey::Named("down"),
                _ => PromptKey::Named(""),
            };
            if feed(app, pk) == Fed::Reprocess {
                return handle_key(app, key);
            }
            Ok(false)
        }
        Mode::CopyGoto { .. } => {
            match key.code {
                KeyCode::Esc => { close_copy_prompt(app); }
                KeyCode::Enter => {
                    let typed = match app.mode {
                        Mode::CopyGoto { ref input } => input.clone(),
                        _ => String::new(),
                    };
                    close_copy_prompt(app);
                    crate::copy_mode::run_goto_line(app, &typed);
                }
                KeyCode::Backspace => {
                    if let Mode::CopyGoto { ref mut input } = app.mode { let _ = input.pop(); }
                    refresh_goto_prompt(app);
                }
                KeyCode::Char(c) => {
                    if let Mode::CopyGoto { ref mut input } = app.mode { input.push(c); }
                    refresh_goto_prompt(app);
                }
                _ => {}
            }
            Ok(false)
        }
        Mode::PaneChooser { .. } => {
            let previous = crate::program_status::focused_identity(app);
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => { app.mode = Mode::Passthrough; }
                KeyCode::Char(d) if d.is_ascii_digit() => {
                    let choice = d.to_digit(10).unwrap() as usize;
                    if let Some((_, path)) = app.display_map.iter().find(|(n, _)| *n == choice) {
                        let win = &mut app.windows[app.active_idx];
                        win.active_path = path.clone();
                        if crate::program_status::focused_identity(app) != previous {
                            crate::program_status::acknowledge_focused(app);
                        }
                    }
                    app.mode = Mode::Passthrough;
                }
                _ => { app.mode = Mode::Passthrough; }
            }
            Ok(false)
        }
        Mode::MenuMode { ref mut menu } => {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => { 
                    app.mode = Mode::Passthrough; 
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if menu.selected > 0 {
                        menu.selected -= 1;
                        while menu.selected > 0 && menu.items.get(menu.selected).map(|i| i.is_separator).unwrap_or(false) {
                            menu.selected -= 1;
                        }
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if menu.selected + 1 < menu.items.len() {
                        menu.selected += 1;
                        while menu.selected + 1 < menu.items.len() && menu.items.get(menu.selected).map(|i| i.is_separator).unwrap_or(false) {
                            menu.selected += 1;
                        }
                    }
                }
                KeyCode::Enter => {
                    if let Some(item) = menu.items.get(menu.selected) {
                        if !item.is_separator && !item.command.is_empty() {
                            let cmd = item.command.clone();
                            app.mode = Mode::Passthrough;
                            let _ = execute_command_string(app, &cmd);
                        } else {
                            app.mode = Mode::Passthrough;
                        }
                    } else {
                        app.mode = Mode::Passthrough;
                    }
                }
                KeyCode::Char(c) => {
                    if let Some((_idx, item)) = menu.items.iter().enumerate().find(|(_, i)| i.key == Some(c)) {
                        if !item.is_separator && !item.command.is_empty() {
                            let cmd = item.command.clone();
                            app.mode = Mode::Passthrough;
                            let _ = execute_command_string(app, &cmd);
                        } else {
                            app.mode = Mode::Passthrough;
                        }
                    }
                }
                _ => {}
            }
            Ok(false)
        }
        Mode::PopupMode { ref mut output, ref mut process, close, ref mut popup_pane, ref mut scroll_offset, .. } => {
            let mut should_close = false;
            let mut exit_status: Option<std::process::ExitStatus> = None;
            
            // If we have a PTY popup, forward keys to it
            if let Some(ref mut pty) = popup_pane {
                match key.code {
                    KeyCode::Esc => {
                        // Check if the child has exited
                        if let Ok(Some(_)) = pty.child.try_wait() {
                            should_close = true;
                        } else {
                            // Forward Escape to the PTY
                            let _ = pty.writer.write_all(b"\x1b");
                        }
                    }
                    KeyCode::Char(c) => {
                        if key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL) {
                            let ctrl = (c as u8) & 0x1F;
                            let _ = pty.writer.write_all(&[ctrl]);
                        } else {
                            let mut buf = [0u8; 4];
                            let s = c.encode_utf8(&mut buf);
                            let _ = pty.writer.write_all(s.as_bytes());
                        }
                    }
                    KeyCode::Enter => { let _ = pty.writer.write_all(b"\r"); }
                    KeyCode::Backspace => { let _ = pty.writer.write_all(b"\x7f"); }
                    KeyCode::Tab => { let _ = pty.writer.write_all(b"\t"); }
                    KeyCode::BackTab => { let _ = pty.writer.write_all(b"\x1b[Z"); }
                    KeyCode::Up => { let _ = pty.writer.write_all(b"\x1b[A"); }
                    KeyCode::Down => { let _ = pty.writer.write_all(b"\x1b[B"); }
                    KeyCode::Right => { let _ = pty.writer.write_all(b"\x1b[C"); }
                    KeyCode::Left => { let _ = pty.writer.write_all(b"\x1b[D"); }
                    KeyCode::Home => { let _ = pty.writer.write_all(b"\x1b[H"); }
                    KeyCode::End => { let _ = pty.writer.write_all(b"\x1b[F"); }
                    KeyCode::PageUp => { let _ = pty.writer.write_all(b"\x1b[5~"); }
                    KeyCode::PageDown => { let _ = pty.writer.write_all(b"\x1b[6~"); }
                    KeyCode::Delete => { let _ = pty.writer.write_all(b"\x1b[3~"); }
                    _ => {}
                }
                // Check if child exited
                if let Ok(Some(status)) = pty.child.try_wait() {
                    if close.closes_on_exit(status.exit_code()) {
                        should_close = true;
                    }
                }
            } else {
                // Non-PTY popup (static output)
                let total_lines = output.lines().count() as u16;
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        if let Some(ref mut proc) = process {
                            let _ = proc.kill();
                        }
                        should_close = true;
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        *scroll_offset = scroll_offset.saturating_sub(1);
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if *scroll_offset < total_lines.saturating_sub(1) {
                            *scroll_offset += 1;
                        }
                    }
                    KeyCode::PageUp => {
                        *scroll_offset = scroll_offset.saturating_sub(10);
                    }
                    KeyCode::PageDown => {
                        *scroll_offset = (*scroll_offset + 10).min(total_lines.saturating_sub(1));
                    }
                    KeyCode::Home | KeyCode::Char('g') => {
                        *scroll_offset = 0;
                    }
                    KeyCode::End | KeyCode::Char('G') => {
                        *scroll_offset = total_lines.saturating_sub(1);
                    }
                    _ => {}
                }
                
                if let Some(ref mut proc) = process {
                    if let Ok(Some(status)) = proc.try_wait() {
                        exit_status = Some(status);
                        if close.closes_on_exit(status.code().unwrap_or(1) as u32) {
                            should_close = true;
                        }
                    }
                }
                
                if let Some(status) = exit_status {
                    if !should_close {
                        output.push_str(&format!("\n[Process exited with status: {}]", status));
                    }
                }
            }
            
            if should_close {
                app.mode = Mode::Passthrough;
            }
            
            Ok(false)
        }
        Mode::ConfirmMode { ref command, key: confirm_key, default_yes, .. } => {
            // One key answers, as tmux's PROMPT_SINGLE prompt does: the
            // confirm key (or Enter with -y) runs the command and any other
            // key closes the prompt (cmd-confirm-before.c:134).
            if !crate::confirm::ConfirmInput::answers(key.code) {
                return Ok(false);
            }
            let yes = crate::confirm::is_yes(confirm_key, default_yes, crate::confirm::ConfirmInput::from_key_code(key.code));
            let cmd = command.clone();
            app.mode = Mode::Passthrough;
            if yes {
                let _ = execute_command_string(app, &cmd);
            }
            Ok(false)
        }
        Mode::ClockMode => {
            // Any key exits clock mode
            app.mode = Mode::Passthrough;
            Ok(false)
        }
        Mode::CustomizeMode { ref options, selected: _, ref filter, editing, .. } => {
            if editing {
                match key.code {
                    KeyCode::Esc => {
                        if let Mode::CustomizeMode { editing: ref mut e, edit_buffer: ref mut eb, .. } = app.mode {
                            *e = false;
                            *eb = String::new();
                        }
                    }
                    KeyCode::Enter => {
                        let pending = match &app.mode {
                            Mode::CustomizeMode { options, selected, edit_buffer, .. } => {
                                Some((options[*selected].0.clone(), edit_buffer.clone()))
                            }
                            _ => None,
                        };
                        if let Some((name, value)) = pending {
                            match crate::server::options::apply_set_option(
                                app, &name, &value, true,
                            ) {
                                Ok(()) => {
                                    app.user_set_options.insert(name.clone());
                                    if let Mode::CustomizeMode {
                                        ref mut options,
                                        selected,
                                        ref mut editing,
                                        ..
                                    } = app.mode
                                    {
                                        options[selected].1 = value;
                                        *editing = false;
                                    }
                                }
                                Err(error) => {
                                    app.status_message = Some((
                                        format!("set-option: {}", error),
                                        Instant::now(),
                                        None,
                                    ));
                                }
                            }
                        }
                    }
                    KeyCode::Backspace => {
                        if let Mode::CustomizeMode { ref mut edit_buffer, ref mut edit_cursor, .. } = app.mode {
                            if *edit_cursor > 0 {
                                edit_buffer.remove(*edit_cursor - 1);
                                *edit_cursor -= 1;
                            }
                        }
                    }
                    KeyCode::Left => {
                        if let Mode::CustomizeMode { ref mut edit_cursor, .. } = app.mode {
                            *edit_cursor = edit_cursor.saturating_sub(1);
                        }
                    }
                    KeyCode::Right => {
                        if let Mode::CustomizeMode { ref mut edit_cursor, ref edit_buffer, .. } = app.mode {
                            if *edit_cursor < edit_buffer.len() { *edit_cursor += 1; }
                        }
                    }
                    KeyCode::Char(c) => {
                        if let Mode::CustomizeMode { ref mut edit_buffer, ref mut edit_cursor, .. } = app.mode {
                            edit_buffer.insert(*edit_cursor, c);
                            *edit_cursor += 1;
                        }
                    }
                    _ => {}
                }
            } else {
                let _visible_count = options.iter()
                    .filter(|(name, _, _)| filter.is_empty() || name.contains(filter.as_str()))
                    .count();
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => { app.mode = Mode::Passthrough; }
                    KeyCode::Up | KeyCode::Char('k') => {
                        if let Mode::CustomizeMode { ref options, ref mut selected, ref filter, ref mut scroll_offset, .. } = app.mode {
                            let visible: Vec<usize> = options.iter().enumerate()
                                .filter(|(_, (name, _, _))| filter.is_empty() || name.contains(filter.as_str()))
                                .map(|(i, _)| i)
                                .collect();
                            if let Some(cur_pos) = visible.iter().position(|&i| i == *selected) {
                                if cur_pos > 0 {
                                    *selected = visible[cur_pos - 1];
                                    if cur_pos - 1 < *scroll_offset {
                                        *scroll_offset = cur_pos - 1;
                                    }
                                }
                            }
                        }
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if let Mode::CustomizeMode { ref options, ref mut selected, ref filter, ref mut scroll_offset, .. } = app.mode {
                            let visible: Vec<usize> = options.iter().enumerate()
                                .filter(|(_, (name, _, _))| filter.is_empty() || name.contains(filter.as_str()))
                                .map(|(i, _)| i)
                                .collect();
                            if let Some(cur_pos) = visible.iter().position(|&i| i == *selected) {
                                if cur_pos + 1 < visible.len() {
                                    *selected = visible[cur_pos + 1];
                                    if cur_pos + 1 >= *scroll_offset + 20 {
                                        *scroll_offset = (cur_pos + 1).saturating_sub(19);
                                    }
                                }
                            }
                        }
                    }
                    KeyCode::Enter => {
                        if let Mode::CustomizeMode { ref options, selected, ref mut editing, ref mut edit_buffer, ref mut edit_cursor, .. } = app.mode {
                            if let Some((_, value, _)) = options.get(selected) {
                                *edit_buffer = value.clone();
                                *edit_cursor = edit_buffer.len();
                                *editing = true;
                            }
                        }
                    }
                    KeyCode::Char('d') => {
                        let pending = match &app.mode {
                            Mode::CustomizeMode { options, selected, .. } => {
                                crate::server::option_catalog::default_for(
                                    &options[*selected].0,
                                )
                                .map(|_| options[*selected].0.clone())
                            }
                            _ => None,
                        };
                        if let Some(name) = pending {
                            crate::server::options::reset_option_to_default(app, &name);
                            let value = crate::server::options::get_option_value(app, &name);
                            if let Mode::CustomizeMode {
                                ref mut options,
                                selected,
                                ..
                            } = app.mode
                            {
                                options[selected].1 = value;
                            }
                        }
                    }
                    KeyCode::Char('/') => {
                        // Enter filter mode via command prompt (simplified: clear filter or apply)
                        if let Mode::CustomizeMode { ref mut filter, ref mut scroll_offset, ref mut selected, .. } = app.mode {
                            if !filter.is_empty() {
                                // Toggle filter off
                                *filter = String::new();
                                *scroll_offset = 0;
                                *selected = 0;
                            }
                            // If filter is empty, we would need a mini prompt; for now users
                            // use the server path for full filter support
                        }
                    }
                    KeyCode::PageUp => {
                        if let Mode::CustomizeMode { ref options, ref mut selected, ref filter, ref mut scroll_offset, .. } = app.mode {
                            let visible: Vec<usize> = options.iter().enumerate()
                                .filter(|(_, (name, _, _))| filter.is_empty() || name.contains(filter.as_str()))
                                .map(|(i, _)| i).collect();
                            if let Some(cur_pos) = visible.iter().position(|&i| i == *selected) {
                                let new_pos = cur_pos.saturating_sub(20);
                                *selected = visible[new_pos];
                                *scroll_offset = new_pos;
                            }
                        }
                    }
                    KeyCode::PageDown => {
                        if let Mode::CustomizeMode { ref options, ref mut selected, ref filter, ref mut scroll_offset, .. } = app.mode {
                            let visible: Vec<usize> = options.iter().enumerate()
                                .filter(|(_, (name, _, _))| filter.is_empty() || name.contains(filter.as_str()))
                                .map(|(i, _)| i).collect();
                            if let Some(cur_pos) = visible.iter().position(|&i| i == *selected) {
                                let new_pos = (cur_pos + 20).min(visible.len().saturating_sub(1));
                                *selected = visible[new_pos];
                                if new_pos >= *scroll_offset + 20 {
                                    *scroll_offset = new_pos.saturating_sub(19);
                                }
                            }
                        }
                    }
                    KeyCode::Home | KeyCode::Char('g') => {
                        if let Mode::CustomizeMode { ref options, ref mut selected, ref filter, ref mut scroll_offset, .. } = app.mode {
                            let first = options.iter().enumerate()
                                .find(|(_, (name, _, _))| filter.is_empty() || name.contains(filter.as_str()))
                                .map(|(i, _)| i);
                            if let Some(idx) = first { *selected = idx; *scroll_offset = 0; }
                        }
                    }
                    KeyCode::End | KeyCode::Char('G') => {
                        if let Mode::CustomizeMode { ref options, ref mut selected, ref filter, ref mut scroll_offset, .. } = app.mode {
                            let last = options.iter().enumerate()
                                .filter(|(_, (name, _, _))| filter.is_empty() || name.contains(filter.as_str()))
                                .map(|(i, _)| i).last();
                            if let Some(idx) = last {
                                *selected = idx;
                                let visible_len = options.iter()
                                    .filter(|(name, _, _)| filter.is_empty() || name.contains(filter.as_str()))
                                    .count();
                                *scroll_offset = visible_len.saturating_sub(20);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(false)
        }
        Mode::BufferChooser { selected } => {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => { app.mode = Mode::Passthrough; }
                KeyCode::Up | KeyCode::Char('k') => {
                    if selected > 0 {
                        if let Mode::BufferChooser { selected: s } = &mut app.mode { *s -= 1; }
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    let max = app.paste_buffers.len().saturating_sub(1);
                    if selected < max {
                        if let Mode::BufferChooser { selected: s } = &mut app.mode { *s += 1; }
                    }
                }
                KeyCode::Enter => {
                    // Paste selected buffer
                    if selected < app.paste_buffers.len() {
                        let text = app.paste_buffers[selected].data.clone();
                        app.mode = Mode::Passthrough;
                        let win = &mut app.windows[app.active_idx];
                        if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                            let _ = write!(p.writer, "{}", text);
                        }
                    } else {
                        app.mode = Mode::Passthrough;
                    }
                }
                KeyCode::Char('d') | KeyCode::Delete => {
                    // Delete selected buffer
                    if selected < app.paste_buffers.len() {
                        app.paste_buffers.remove(selected);
                        if let Mode::BufferChooser { selected: s } = &mut app.mode {
                            if *s >= app.paste_buffers.len() && *s > 0 { *s -= 1; }
                        }
                        if app.paste_buffers.is_empty() { app.mode = Mode::Passthrough; }
                    }
                }
                _ => {}
            }
            Ok(false)
        }
    }
}

pub fn move_focus(app: &mut AppState, dir: FocusDir) {
    let win = &mut app.windows[app.active_idx];
    let mut rects: Vec<(Vec<usize>, Rect)> = Vec::new();
    compute_rects(&win.root, app.last_window_area, &mut rects);
    let mut active_idx = None;
    for (i, (path, _)) in rects.iter().enumerate() { if *path == win.active_path { active_idx = Some(i); break; } }
    let Some(ai) = active_idx else { return; };
    let (_, arect) = &rects[ai];
    // Collect pane IDs for MRU-based tie-breaking (issue #70)
    let pane_ids: Vec<usize> = rects.iter().map(|(path, _)| {
        crate::tree::get_active_pane_id(&win.root, path).unwrap_or(usize::MAX)
    }).collect();
    // Try direct neighbour first, then wrap to opposite edge (tmux parity #61)
    let target = find_best_pane_in_direction(&rects, ai, arect, dir, &pane_ids, &win.pane_mru)
        .or_else(|| find_wrap_target(&rects, ai, arect, dir, &pane_ids, &win.pane_mru));
    if let Some(ni) = target {
        // Update MRU: push the newly focused pane to front
        if let Some(new_pane_id) = pane_ids.get(ni) {
            crate::tree::touch_mru(&mut win.pane_mru, *new_pane_id);
        }
        win.active_path = rects[ni].0.clone();
    }
}

pub fn move_focus_preserving_zoom(app: &mut AppState, dir: FocusDir) {
    if app.windows.get(app.active_idx).map_or(false, |w| w.zoom_saved.is_some()) {
        let old_path = app.windows[app.active_idx].active_path.clone();
        toggle_zoom(app);
        move_focus(app, dir);
        toggle_zoom(app);
        if app.windows[app.active_idx].active_path == old_path {
            app.last_pane_path = old_path;
        }
    } else {
        move_focus(app, dir);
    }
}

/// Spatial pane navigation: find the best pane in the given direction.
/// Prefers panes that overlap on the perpendicular axis (visually adjacent),
/// then picks the closest by primary-axis gap, tie-broken by MRU recency
/// when multiple candidates have the same geometry (tmux parity #70).
pub fn find_best_pane_in_direction(
    rects: &[(Vec<usize>, Rect)],
    ai: usize,
    arect: &Rect,
    dir: FocusDir,
    pane_ids: &[usize],
    pane_mru: &[usize],
) -> Option<usize> {
    // Center of the active pane (scaled by 2 to avoid fractional math)
    let acx = arect.x as i32 * 2 + arect.width as i32;
    let acy = arect.y as i32 * 2 + arect.height as i32;

    // Check whether two 1-D ranges [a_start, a_start+a_len) and [b_start, b_start+b_len) overlap
    let ranges_overlap = |a_start: u16, a_len: u16, b_start: u16, b_len: u16| -> bool {
        let a_end = a_start + a_len;
        let b_end = b_start + b_len;
        a_start < b_end && b_start < a_end
    };

    // (index, primary_gap, perp_center_dist, has_perp_overlap, mru_rank)
    let mut best: Option<(usize, u32, i32, bool, usize)> = None;

    for (i, (_, r)) in rects.iter().enumerate() {
        if i == ai { continue; }
        // Primary-axis gap: the pane must be in the correct direction
        let (primary_gap, perp_overlap) = match dir {
            FocusDir::Left => {
                if r.x + r.width > arect.x { continue; }
                let gap = (arect.x - (r.x + r.width)) as u32;
                let overlap = ranges_overlap(r.y, r.height, arect.y, arect.height);
                (gap, overlap)
            }
            FocusDir::Right => {
                if r.x < arect.x + arect.width { continue; }
                let gap = (r.x - (arect.x + arect.width)) as u32;
                let overlap = ranges_overlap(r.y, r.height, arect.y, arect.height);
                (gap, overlap)
            }
            FocusDir::Up => {
                if r.y + r.height > arect.y { continue; }
                let gap = (arect.y - (r.y + r.height)) as u32;
                let overlap = ranges_overlap(r.x, r.width, arect.x, arect.width);
                (gap, overlap)
            }
            FocusDir::Down => {
                if r.y < arect.y + arect.height { continue; }
                let gap = (r.y - (arect.y + arect.height)) as u32;
                let overlap = ranges_overlap(r.x, r.width, arect.x, arect.width);
                (gap, overlap)
            }
        };

        // Perpendicular center distance (how far off-center the candidate is)
        let rcx = r.x as i32 * 2 + r.width as i32;
        let rcy = r.y as i32 * 2 + r.height as i32;
        let perp_dist = match dir {
            FocusDir::Left | FocusDir::Right => (rcy - acy).abs(),
            FocusDir::Up | FocusDir::Down => (rcx - acx).abs(),
        };

        // MRU rank: lower = more recently used (tmux parity #70)
        let rank = pane_ids.get(i)
            .map(|id| crate::tree::mru_rank(pane_mru, *id))
            .unwrap_or(usize::MAX);

        let dominated = if let Some((_, bg, bd, bo, br)) = best {
            // Prefer: (1) perp-overlapping over non-overlapping,
            //         (2) smaller primary gap,
            //         (3) among overlapping candidates with same gap → MRU (tmux parity #70),
            //         (4) among non-overlapping candidates → perpendicular center distance,
            //         (5) final fallback → MRU rank
            if perp_overlap && !bo {
                false  // new candidate has overlap, current best doesn't → new wins
            } else if !perp_overlap && bo {
                true   // current best has overlap, new doesn't → new loses
            } else if primary_gap < bg {
                false  // closer on primary axis
            } else if primary_gap > bg {
                true   // farther on primary axis
            } else if perp_overlap && bo {
                // Both candidates overlap the active pane's perpendicular
                // range with the same primary gap — use MRU directly.
                // tmux does NOT compare center distance for overlapping
                // candidates; it picks the most recently focused one.
                rank >= br
            } else if perp_dist < bd {
                false  // neither overlaps → closer perpendicular center
            } else if perp_dist > bd {
                true   // farther perpendicular center
            } else {
                rank >= br  // same geometry → MRU tie-break
            }
        } else {
            false  // no best yet
        };

        if !dominated {
            best = Some((i, primary_gap, perp_dist, perp_overlap, rank));
        }
    }

    best.map(|(idx, _, _, _, _)| idx)
}

/// Wrap-around pane navigation (tmux parity #61): when no pane exists in the
/// requested direction, wrap to the pane on the opposite edge.
/// For Right → leftmost pane, Left → rightmost, Down → topmost, Up → bottommost.
/// Prefers panes with perpendicular overlap, then closest to center.
pub fn find_wrap_target(
    rects: &[(Vec<usize>, Rect)],
    ai: usize,
    arect: &Rect,
    dir: FocusDir,
    pane_ids: &[usize],
    pane_mru: &[usize],
) -> Option<usize> {
    let acx = arect.x as i32 * 2 + arect.width as i32;
    let acy = arect.y as i32 * 2 + arect.height as i32;

    let ranges_overlap = |a_start: u16, a_len: u16, b_start: u16, b_len: u16| -> bool {
        let a_end = a_start + a_len;
        let b_end = b_start + b_len;
        a_start < b_end && b_start < a_end
    };

    // (index, edge_score, perp_center_dist, has_perp_overlap, mru_rank)
    // edge_score: lower = better (closer to the target edge after wrapping)
    let mut best: Option<(usize, i32, i32, bool, usize)> = None;

    for (i, (_, r)) in rects.iter().enumerate() {
        if i == ai { continue; }

        let (edge_score, perp_overlap) = match dir {
            // Going right, wrap to leftmost → prefer smallest x
            FocusDir::Right => {
                (r.x as i32, ranges_overlap(r.y, r.height, arect.y, arect.height))
            }
            // Going left, wrap to rightmost → prefer largest x+width (negate)
            FocusDir::Left => {
                (-((r.x + r.width) as i32), ranges_overlap(r.y, r.height, arect.y, arect.height))
            }
            // Going down, wrap to topmost → prefer smallest y
            FocusDir::Down => {
                (r.y as i32, ranges_overlap(r.x, r.width, arect.x, arect.width))
            }
            // Going up, wrap to bottommost → prefer largest y+height (negate)
            FocusDir::Up => {
                (-((r.y + r.height) as i32), ranges_overlap(r.x, r.width, arect.x, arect.width))
            }
        };

        let rcx = r.x as i32 * 2 + r.width as i32;
        let rcy = r.y as i32 * 2 + r.height as i32;
        let perp_dist = match dir {
            FocusDir::Left | FocusDir::Right => (rcy - acy).abs(),
            FocusDir::Up | FocusDir::Down => (rcx - acx).abs(),
        };

        let rank = pane_ids.get(i)
            .map(|id| crate::tree::mru_rank(pane_mru, *id))
            .unwrap_or(usize::MAX);

        let dominated = if let Some((_, be, bd, bo, br)) = best {
            if perp_overlap && !bo {
                false
            } else if !perp_overlap && bo {
                true
            } else if edge_score < be {
                false
            } else if edge_score > be {
                true
            } else if perp_overlap && bo {
                // Both overlap with same edge score → MRU (tmux parity #70)
                rank >= br
            } else if perp_dist < bd {
                false
            } else if perp_dist > bd {
                true
            } else {
                rank >= br  // same geometry → MRU tie-break
            }
        } else {
            false
        };

        if !dominated {
            best = Some((i, edge_score, perp_dist, perp_overlap, rank));
        }
    }

    // Tmux parity (#141): wrapped navigation must stay within the same
    // column (U/D) or row (L/R). If no candidate overlaps on the
    // perpendicular axis, the pane is alone in its row/column and
    // navigation should stay put (no-op) rather than jump sideways.
    best.filter(|(_, _, _, has_overlap, _)| *has_overlap)
        .map(|(idx, _, _, _, _)| idx)
}

/// Encode a crossterm `KeyEvent` into the byte sequence that should be
/// written to the child PTY.  Extracted as a standalone function so it can
/// be unit-tested without needing a full `AppState`.
///
/// Returns `None` for key codes we don't handle (F-keys, etc.).
/// Compute xterm modifier parameter: 1 + Shift*1 + Alt*2 + Ctrl*4.
/// Returns 1 when no modifiers are held (callers use >1 to decide whether to
/// emit the extended `;mod` form).
fn modifier_param(mods: KeyModifiers) -> u8 {
    let mut m: u8 = 1;
    if mods.contains(KeyModifiers::SHIFT) { m += 1; }
    if mods.contains(KeyModifiers::ALT) { m += 2; }
    if mods.contains(KeyModifiers::CONTROL) { m += 4; }
    m
}

/// Parse modifier+special key names like "C-Left", "S-Right", "C-S-Up",
/// "C-M-Home", etc. and return the xterm escape sequence.
/// Returns None if the string isn't a recognized modified special key.
pub fn parse_modified_special_key(s: &str) -> Option<String> {
    let upper = s.to_uppercase();
    // Extract modifier prefixes and base key name
    let mut rest = upper.as_str();
    let mut bits: u8 = 0;
    loop {
        if rest.starts_with("C-") { bits |= 4; rest = &rest[2..]; }
        else if rest.starts_with("M-") { bits |= 2; rest = &rest[2..]; }
        else if rest.starts_with("S-") { bits |= 1; rest = &rest[2..]; }
        else { break; }
    }
    if bits == 0 { return None; } // no modifiers found
    let m = bits + 1; // xterm modifier param = 1 + modifier bits
    // Match the base key name
    match rest {
        // Enter is the second modified special key whose Windows encoding is
        // NOT a CSI sequence (issue #611, same shape as Backspace in #610).
        //
        // Measured by writing each candidate into a real pseudoconsole, the
        // same thing psmux gives a pane:
        //   ESC [ 13;2 ~   (S-Enter)  -> ZERO input records
        //   ESC [ 13;3 ~   (M-Enter)  -> ZERO input records
        //   1b 0d                     -> REC DOWN vk=0x0D uChar=0x000D ctrl=0x0002 [LALT]
        // So the CSI form silently delivered nothing at all to a pane child,
        // while ESC CR is what ConPTY turns back into a modified Return.  It
        // is also what `encode_key_event` already sends for a modified Enter
        // typed by a real user, so the binding and the keystroke now agree,
        // and it matches tmux, whose `M-Enter` is written as the `\033` prefix
        // (input-keys.c) followed by the key's own CR.
        "ENTER" | "RETURN" | "CR" => {
            #[cfg(windows)]
            {
                if bits & 4 == 0 {
                    // Shift and/or Alt: ESC CR, the pair libuv reports as
                    // meta+return so node TUIs insert a newline.
                    return Some("\x1b\r".to_string());
                }
                if bits == 4 {
                    // Plain Ctrl+Enter is LF, matching Windows Terminal and the
                    // native VK_RETURN injection payload (#409).
                    return Some("\n".to_string());
                }
            }
            Some(format!("\x1b[13;{}~", m))
        }
        "TAB" => Some(format!("\x1b[9;{}~", m)),
        "BTAB" | "BACKTAB" => {
            // Shift is implicit in BackTab; ensure Shift bit is set in the bitmask
            let sm = (bits | 1) + 1;
            Some(format!("\x1b[9;{}~", sm))
        }
        // Backspace is the one modified special key whose Windows encoding is a
        // RAW BYTE rather than a CSI sequence, so it cannot use `m` (issue #610).
        //
        // Measured against a real pseudoconsole (the same thing psmux gives a
        // pane), in both directions:
        //   * ConPTY's input parser turns the byte 0x7f into VK_BACK with no
        //     modifiers, and the byte 0x08 into VK_BACK with LEFT_CTRL_PRESSED.
        //   * conhost's own record to VT encoder produces exactly those two
        //     bytes for Backspace and Ctrl+Backspace, and 1b 7f for Alt+Backspace.
        // So 0x08 is not an approximation of Ctrl+Backspace on Windows, it IS
        // the encoding, and it is what a record reading app such as PSReadLine
        // needs to run BackwardKillWord.
        //
        // A CSI form would deliver NOTHING: ESC [ 127;5 u, ESC [ 8;5 u and
        // ESC [ 27;5;127 ~ were all measured to be silently discarded by the
        // ConPTY input parser, producing zero input records.
        //
        // Alt takes the usual ESC prefix, matching tmux 3.4, whose
        // `send-keys M-BSpace` writes 1b 7f into the pane.  Shift has no
        // distinct encoding on either side (conhost sends plain 0x7f for
        // Shift+Backspace), so S- collapses onto the unmodified byte.
        "BSPACE" | "BACKSPACE" => {
            let base = if bits & 4 != 0 { '\u{8}' } else { '\u{7f}' };
            if bits & 2 != 0 {
                Some(format!("\x1b{}", base))
            } else {
                Some(base.to_string())
            }
        }
        "LEFT" => Some(format!("\x1b[1;{}D", m)),
        "RIGHT" => Some(format!("\x1b[1;{}C", m)),
        "UP" => Some(format!("\x1b[1;{}A", m)),
        "DOWN" => Some(format!("\x1b[1;{}B", m)),
        "HOME" => Some(format!("\x1b[1;{}H", m)),
        "END" => Some(format!("\x1b[1;{}F", m)),
        "INSERT" | "IC" => Some(format!("\x1b[2;{}~", m)),
        "DELETE" | "DC" => Some(format!("\x1b[3;{}~", m)),
        "PAGEUP" | "PPAGE" => Some(format!("\x1b[5;{}~", m)),
        "PAGEDOWN" | "NPAGE" => Some(format!("\x1b[6;{}~", m)),
        s if s.starts_with('F') && s.len() >= 2 => {
            if let Ok(n) = s[1..].parse::<u8>() {
                let seq = encode_fkey(n, m);
                if seq.is_empty() { None } else { Some(String::from_utf8_lossy(&seq).into_owned()) }
            } else { None }
        }
        _ => None,
    }
}

/// Encode an F-key with optional xterm modifier parameter.
fn encode_fkey(n: u8, m: u8) -> Vec<u8> {
    // F1-F4 use SS3 when unmodified, CSI with modifier when modified.
    let (prefix, num) = match n {
        1 => if m > 1 { ("", Some((11, 'P'))) } else { return b"\x1bOP".to_vec() },
        2 => if m > 1 { ("", Some((12, 'Q'))) } else { return b"\x1bOQ".to_vec() },
        3 => if m > 1 { ("", Some((13, 'R'))) } else { return b"\x1bOR".to_vec() },
        4 => if m > 1 { ("", Some((14, 'S'))) } else { return b"\x1bOS".to_vec() },
        5 => ("", Some((15, '~'))),
        6 => ("", Some((17, '~'))),
        7 => ("", Some((18, '~'))),
        8 => ("", Some((19, '~'))),
        9 => ("", Some((20, '~'))),
        10 => ("", Some((21, '~'))),
        11 => ("", Some((23, '~'))),
        12 => ("", Some((24, '~'))),
        _ => return Vec::new(),
    };
    let _ = prefix;
    if let Some((code, suffix)) = num {
        if suffix == '~' {
            if m > 1 { format!("\x1b[{};{}~", code, m).into_bytes() }
            else { format!("\x1b[{}~", code).into_bytes() }
        } else {
            // F1-F4 modified: \x1b[1;{mod}P/Q/R/S
            format!("\x1b[1;{}{}", m, suffix).into_bytes()
        }
    } else {
        Vec::new()
    }
}

/// Convert a character into the byte produced by Ctrl+<char> for `send-keys`,
/// matching tmux's input-keys.c `standard_map` semantics.
///
/// This is used by `send-keys C-x` (and `C-M-x`) to produce the correct
/// terminal byte for non-letter keys. For example:
///   * `C-/` -> 0x1f (^_)        (NOT 0x0f, which is the naive `'/' & 0x1f`)
///   * `C-?` -> 0x7f (DEL)
///   * `C-3` -> 0x1b (ESC), `C-4` -> 0x1c, ..., `C-7` -> 0x1f
///   * `C-Space`, `C-2` -> 0x00 (NUL)
///   * `C-@`..`C-~` (letters and a few punctuation) -> `c & 0x1f`
///   * `C-!` -> '1' (literal printable, per tmux remap)
///
/// Returns `None` for keys that have no defined Ctrl encoding (tmux rejects
/// these by returning -1 from `input_key_vt10x`).
pub fn ctrl_char_send_keys_byte(c: char) -> Option<u8> {
    if !c.is_ascii() { return None; }
    let b = c as u8;
    // tmux input-keys.c standard_map: special punctuation/digit remaps.
    // Pairs: input char -> output byte. Some remaps are to printable ASCII
    // (e.g. C-! -> '1'); others to control bytes (e.g. C-/ -> 0x1f).
    let remap: &[(u8, u8)] = &[
        (b'1', b'1'), (b'!', b'1'),
        (b'9', b'9'), (b'(', b'9'),
        (b'0', b'0'), (b')', b'0'),
        (b'=', b'='), (b'+', b'+'),
        (b';', b';'), (b':', b';'),
        (b'\'', b'\''), (b'"', b'\''),
        (b',', b','), (b'<', b','),
        (b'.', b'.'), (b'>', b'.'),
        (b'/', 0x1f), (b'-', 0x1f),
        (b'8', 0x7f), (b'?', 0x7f),
        (b' ', 0x00), (b'2', 0x00),
    ];
    if let Some(&(_, v)) = remap.iter().find(|(k, _)| *k == b) {
        return Some(v);
    }
    // Digits 3-7 map to C0 codes 0x1b-0x1f.
    if (b'3'..=b'7').contains(&b) {
        return Some(b - 0x18);
    }
    // Standard Ctrl+letter/punct range '@'..'~' -> mask with 0x1f.
    if (b'@'..=b'~').contains(&b) {
        return Some(b.to_ascii_lowercase() & 0x1f);
    }
    None
}

/// The spelling the `send-keys` token arms expect for a modified CHARACTER
/// key written in any modifier order, or `None` when `token` is not one.
///
/// tmux reads `C-`, `M-` and `S-` in any order and case
/// (key-string.c:213 key_string_get_modifiers), so `M-C-a`, `c-m-a` and
/// `S-M-C-a` all name the same key as `C-M-a`.  The send-keys arms match on
/// fixed prefixes instead, and took the character at a fixed offset: `M-C-a`
/// went to the `M-` arm and wrote ESC `C` (1B 43), `C-S-a` to the `C-` arm
/// and wrote Ctrl+S (0x13), `S-M-a` was typed as the text `S-M-a`, and
/// `M-Space` wrote ESC `S`.
///
/// The canonical spelling follows tmux's VT10x encoding (input-keys.c
/// input_key_vt10x), which ignores Shift on a character ("no terminal will
/// send <base key>|SHIFT"): Shift is dropped, except on a Ctrl + non letter
/// key, whose `C-S-` arm keeps it for a record reading pane (#394, #623).
/// Ctrl folds a letter to lower case (`C-A` is `C-a`, both 0x01).
///
/// Results: `C-x`, `C-S-x`, `C-M-x`, `M-x`, `C-Space`, `M-Space`,
/// `C-M-Space`, `M-Escape`, or the bare character for Shift alone.  Names
/// that are not a single character, Space or Escape (arrows, F keys, Enter,
/// Tab, BSpace, which `parse_modified_special_key` already reads in any
/// order) give `None`, as does an unmodified token.
pub(crate) fn canonical_modified_char_name(token: &str) -> Option<String> {
    // Only a token that starts with a modifier prefix is a candidate; a
    // plain word must stay text (`send-keys S-M-a` aside, "S" alone is text).
    let has_prefix = token.len() > 2
        && matches!(token.as_bytes()[0].to_ascii_uppercase(), b'C' | b'M' | b'S')
        && token.as_bytes()[1] == b'-';
    if !has_prefix {
        return None;
    }
    let (code, mods) = crate::config::parse_key_string(token)?;
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let meta = mods.contains(KeyModifiers::ALT);
    let shift = mods.contains(KeyModifiers::SHIFT);
    if !(ctrl || meta || shift) {
        return None;
    }
    match code {
        KeyCode::Esc if meta => Some("M-Escape".to_string()),
        KeyCode::Char(' ') => Some(match (ctrl, meta) {
            (true, true) => "C-M-Space".to_string(),
            (true, false) => "C-Space".to_string(),
            (false, true) => "M-Space".to_string(),
            (false, false) => " ".to_string(),
        }),
        KeyCode::Char(c) => {
            let c = if ctrl && c.is_ascii_alphabetic() { c.to_ascii_lowercase() } else { c };
            Some(match (ctrl, meta) {
                (true, true) => format!("C-M-{}", c),
                (true, false) if shift && !c.is_ascii_alphabetic() => format!("C-S-{}", c),
                (true, false) => format!("C-{}", c),
                (false, true) => format!("M-{}", c),
                (false, false) => c.to_string(),
            })
        }
        _ => None,
    }
}

pub fn encode_key_event(key: &KeyEvent) -> Option<Vec<u8>> {
    let encoded: Vec<u8> = match key.code {
        // AltGr detection: On Windows, AltGr is reported as Ctrl+Alt by the
        // console subsystem / crossterm.  International keyboards (German,
        // Czech, Polish, …) use AltGr to produce characters like \ @ { } [ ]
        // | ~ €.  crossterm delivers these as KeyCode::Char(produced_char)
        // with CONTROL|ALT modifiers.  The produced character is NOT an ASCII
        // letter (a-z), so we can distinguish AltGr from genuine Ctrl+Alt
        // combos and forward the character as-is.
        KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.modifiers.contains(KeyModifiers::ALT)
            && !c.is_ascii_lowercase() => {
            // AltGr-produced character — forward it verbatim (UTF-8).
            let mut buf = [0u8; 4];
            c.encode_utf8(&mut buf);
            buf[..c.len_utf8()].to_vec()
        }
        KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::CONTROL) && key.modifiers.contains(KeyModifiers::ALT) => {
            // Genuine Ctrl+Alt+letter — encode as ESC + ctrl-char.
            let ctrl_char = (c as u8) & 0x1F;
            vec![0x1b, ctrl_char]
        }
        KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::ALT) => {
            format!("\x1b{}", c).into_bytes()
        }
        KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::CONTROL) => {
            // Use the tmux-parity control mapping so punctuation collapses to the
            // correct C0 byte: C-/ -> 0x1f (^_), C-- (Ctrl+Shift+-) -> 0x1f, etc.
            // The naive `c & 0x1f` mis-mapped these (e.g. '/' -> 0x0f ^O, issue
            // #226) and broke neovim's Ctrl+/ comment-toggle under ConPTY
            // terminals like Alacritty/WezTerm (issue #394).
            let ctrl_char = ctrl_char_send_keys_byte(c).unwrap_or((c as u8) & 0x1F);
            vec![ctrl_char]
        }
        KeyCode::Char(c) if (c as u32) >= 0x01 && (c as u32) <= 0x1A => {
            vec![c as u8]
        }
        KeyCode::Char(c) => {
            format!("{}", c).into_bytes()
        }
        KeyCode::Enter => {
            let m = modifier_param(key.modifiers);
            if m > 1 {
                // On Windows, CSI 13;mod~ is non-standard and dropped by ConPTY.
                // Send ESC+CR (\x1b\r) for Shift/Alt+Enter — the same bytes VS Code's
                // xterm.js sends.  libuv preserves ESC as Alt prefix, so Node.js apps
                // (Claude Code) receive \x1b\r and interpret it as Shift+Enter.
                // Ctrl+Enter and Ctrl+Shift+Enter still use CSI encoding (those are
                // less common and consumed by other layers).
                #[cfg(windows)]
                {
                    let has_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                    let has_alt = key.modifiers.contains(KeyModifiers::ALT);
                    let has_shift = key.modifiers.contains(KeyModifiers::SHIFT);
                    if !has_ctrl {
                        return Some(b"\x1b\r".to_vec());
                    }
                    // Plain Ctrl+Enter: LF (0x0A), matching Windows Terminal and the
                    // native VK_RETURN injection payload (#409).  This is the byte
                    // fallback used only when native injection is unavailable.
                    if has_ctrl && !has_alt && !has_shift {
                        return Some(b"\n".to_vec());
                    }
                }
                // Non-Windows or other Ctrl combos: xterm modified-Enter: CSI 13 ; mod ~
                format!("\x1b[13;{}~", m).into_bytes()
            } else {
                b"\r".to_vec()
            }
        }
        KeyCode::Tab => {
            let m = modifier_param(key.modifiers);
            if m > 1 {
                // xterm modified-Tab: CSI 9 ; mod ~
                format!("\x1b[9;{}~", m).into_bytes()
            } else {
                b"\t".to_vec()
            }
        }
        KeyCode::BackTab => {
            let m = modifier_param(key.modifiers);
            if m > 1 {
                // Shift is implicit in BackTab; add it back for the modifier param
                let sm = m | 1; // ensure Shift bit is set
                format!("\x1b[9;{}~", sm).into_bytes()
            } else {
                b"\x1b[Z".to_vec()
            }
        }
        KeyCode::Backspace => b"\x08".to_vec(),
        // M-Escape is the meta prefix plus Escape in tmux (input-keys.c), so
        // Alt+Escape (a front end's `ESC ESC`, #766) keeps both bytes.
        KeyCode::Esc if key.modifiers.contains(KeyModifiers::ALT) => b"\x1b\x1b".to_vec(),
        KeyCode::Esc => b"\x1b".to_vec(),
        // Arrow keys and special keys with xterm modifier encoding.
        // Format: \x1b[1;{mod}{letter} where mod = 1 + Shift*1 + Alt*2 + Ctrl*4
        KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down |
        KeyCode::Home | KeyCode::End => {
            let letter = match key.code {
                KeyCode::Up => 'A', KeyCode::Down => 'B',
                KeyCode::Right => 'C', KeyCode::Left => 'D',
                KeyCode::Home => 'H', KeyCode::End => 'F',
                _ => unreachable!(),
            };
            let m = modifier_param(key.modifiers);
            if m > 1 {
                format!("\x1b[1;{}{}", m, letter).into_bytes()
            } else {
                format!("\x1b[{}", letter).into_bytes()
            }
        }
        // Tilde-style keys: \x1b[{N};{mod}~ when modifiers present
        KeyCode::Insert | KeyCode::Delete | KeyCode::PageUp | KeyCode::PageDown => {
            let n = match key.code {
                KeyCode::Insert => 2, KeyCode::Delete => 3,
                KeyCode::PageUp => 5, KeyCode::PageDown => 6,
                _ => unreachable!(),
            };
            let m = modifier_param(key.modifiers);
            if m > 1 {
                format!("\x1b[{};{}~", n, m).into_bytes()
            } else {
                format!("\x1b[{}~", n).into_bytes()
            }
        }
        KeyCode::F(n) => {
            let m = modifier_param(key.modifiers);
            encode_fkey(n, m)
        }
        _ => return None,
    };
    Some(encoded)
}

/// Map a CSI cursor key (`ESC [` A/B/C/D/H/F) to its SS3 form (`ESC O` x) when the
/// target pane is in DECCKM application-cursor-keys mode; `None` keeps the CSI form.
///
/// Apps that enable application-cursor mode (via `ESC [ ? 1 h`), notably
/// PowerShell/PSReadLine reached through an SSH pane, expect SS3 for unmodified
/// arrows/Home/End and echo the raw escape when handed CSI instead. Local panes
/// usually leave the mode off, so the mismatch only bites over SSH. Modified cursor
/// keys stay xterm CSI (`ESC [ 1 ; mod x`); they are longer than 3 bytes, so the
/// `len() == 3` guard skips them. tmux parity (`input_key`, `MODE_KCURSOR`).
pub(crate) fn csi_cursor_to_ss3(seq: &[u8], app_cursor: bool) -> Option<[u8; 3]> {
    if app_cursor
        && seq.len() == 3
        && seq[0] == 0x1b
        && seq[1] == b'['
        && matches!(seq[2], b'A' | b'B' | b'C' | b'D' | b'H' | b'F')
    {
        Some([0x1b, b'O', seq[2]])
    } else {
        None
    }
}

/// Write a key's byte sequence to a pane, upgrading a CSI cursor key to its SS3
/// form when the pane is in DECCKM application-cursor mode (see csi_cursor_to_ss3).
/// The transform no-ops on every other sequence, so all named keys route through
/// this uniformly. Does not flush; callers flush once after the write.
pub(crate) fn write_key_seq(p: &mut crate::types::Pane, seq: &[u8]) {
    let app_cursor = p.term.lock()
        .map(|t| t.screen().application_cursor())
        .unwrap_or(false);
    match csi_cursor_to_ss3(seq, app_cursor) {
        Some(ss3) => write_pane_input(p, &ss3),
        None => write_pane_input(p, seq),
    }
}

/// The bytes an unmodified F1..F12 is written to a pane as, tmux's
/// `input_key_defaults` (input-keys.c: `\033OP` .. `\033[24~`).  Empty for
/// anything else.  Every press of the same key writes the same bytes: the
/// first F10 that Far Manager 3.0.6364 appeared to swallow (issue #623) was
/// byte identical to the second, and was eaten by the autocompletion list that
/// a stray colour reply had opened.
pub(crate) fn function_key_seq(n: u8) -> &'static str {
    match n {
        1 => "\x1bOP",
        2 => "\x1bOQ",
        3 => "\x1bOR",
        4 => "\x1bOS",
        5 => "\x1b[15~",
        6 => "\x1b[17~",
        7 => "\x1b[18~",
        8 => "\x1b[19~",
        9 => "\x1b[20~",
        10 => "\x1b[21~",
        11 => "\x1b[23~",
        12 => "\x1b[24~",
        _ => "",
    }
}

/// One key press + release in WIN32 INPUT MODE, the exact wire form Windows
/// Terminal sends and conhost's input state machine parses:
/// `ESC [ Vk ; Sc ; Uc ; Kd ; Cs ; Rc _`, with `Kd` 1 for the press and 0 for
/// the release.
#[cfg(windows)]
pub(crate) fn win32_input_key_seq(vk: u16, scan: u16, uchar: u16, ctrl_state: u32) -> String {
    format!(
        "\x1b[{};{};{};1;{};1_\x1b[{};{};{};0;{};1_",
        vk, scan, uchar, ctrl_state,
        vk, scan, uchar, ctrl_state,
    )
}

/// May a key go to this pane as a win32 input mode record at all?
///
/// Issue #845.  The record form is only meaningful to a console host that
/// parses it, and a host that does announces so by asking its terminal for
/// win32 input mode (`CSI ?9001h`) as the first bytes it writes.  Windows
/// Terminal sends records only after that request, and so must psmux.  A host
/// that predates the mode never asks, and does not parse the records either:
/// measured with OpenConsole 1.0.2005 (May 2020, before win32 input mode) in
/// front of a raw mode node child, every record arrived as its literal text
/// (`ESC[38;72;0;1;256;1_ESC[38;72;0;0;256;1_` for Up), and the reporter's
/// Windows 10 19045 inbox conhost delivered nothing at all for Up, Left,
/// Home, F5, a latched Escape and `send-keys -l "ESC[A"`.  The very same keys
/// as plain VT bytes, which is what tmux writes to a pane (input-keys.c
/// `input_key_defaults`), arrive on both hosts.
///
/// `host_requested` is [`pane_host_parses_win32_input`]; `wanted` is the
/// caller's own reason for the record form (#729 VT reader, #623 record
/// reader, #305 Ctrl+letter, #588 latch).  Pure so the matrix is pinned by
/// unit tests on any host.
#[cfg(windows)]
pub(crate) fn win32_key_record_allowed(host_requested: bool, wanted: bool) -> bool {
    host_requested && wanted
}

/// Did this pane's console host ask for win32 input mode (`CSI ?9001h`)?
///
/// Read from the LIVE parser (copy mode swaps a frozen snapshot into `term`),
/// where `vt100::Screen` records the request from the host's startup output.
/// Issue #845: see [`win32_key_record_allowed`].  Issue #1097: see
/// [`host_parses_win32_input`] for the request that is not the host's.
#[cfg(windows)]
pub(crate) fn pane_host_parses_win32_input(p: &crate::types::Pane) -> bool {
    let requested = p.live_parser()
        .lock()
        .map(|parser| parser.screen().win32_input_requested())
        .unwrap_or(false);
    host_parses_win32_input(requested, win32_input_host_build(), pane_host_is_supplied())
}

/// The Windows build [`pane_host_parses_win32_input`] judges the host by.
/// Unit tests model their host by its output alone, whatever machine runs
/// them, so there the build is unknown unless a test sets one for its thread.
///
/// Asked on every key written to a pane, so it is read once per process: the
/// build does not change while the server runs, and neither does the
/// `PSMUX_FAKE_WIN_BUILD` it was started with.
#[cfg(all(windows, not(test)))]
fn win32_input_host_build() -> Option<u32> {
    static BUILD: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *BUILD.get_or_init(crate::ssh_input::windows_build_number)
}
#[cfg(all(windows, test))]
thread_local! {
    pub(crate) static TEST_WIN32_INPUT_HOST_BUILD: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}
#[cfg(all(windows, test))]
fn win32_input_host_build() -> Option<u32> {
    TEST_WIN32_INPUT_HOST_BUILD.with(|b| b.get())
}

/// The first Windows build whose inbox console host can parse win32 input
/// mode.  Windows 10's inbox conhost (the 19041 code base, 10.0.19041.320 on
/// 19045) predates the mode: it never asks for it, and it drops a record
/// written in that form (#845).  Builds from 22000 on keep the stream's word.
#[cfg(windows)]
pub(crate) const WIN32_INPUT_INBOX_MIN_BUILD: u32 = 22000;

/// May a `CSI ?9001h` in this pane's output be taken as its console host's?
///
/// Issue #1097.  The Windows 10 inbox conhost passes a program's own request
/// through to psmux unparsed, and at the very start of the stream, where a
/// host that does parse the mode writes its own: measured on 19045 with a raw
/// mode node child that asks for it (as Ink based TUIs do on Windows), the
/// pane's stream began `ESC[?9001h ESC[2J ESC[m ESC[H`, and without that
/// child `ESC[2J ESC[m ESC[H`.  psmux then wrote the #729 records, which that
/// host drops, so the child read nothing for Up, F5 or C-Right.  So on that
/// host the request is never the host's.  A host supplied with
/// `PSMUX_CONPTY_DIR` (OpenConsole) parses the mode and asks for it itself,
/// and keeps the stream's word.
#[cfg(windows)]
pub(crate) fn host_parses_win32_input(requested: bool, build: Option<u32>, supplied_host: bool) -> bool {
    requested && !windows10_inbox_host(build, supplied_host)
}

/// Do this process's panes run under Windows 10's inbox conhost, the host
/// before build [`WIN32_INPUT_INBOX_MIN_BUILD`] that no `PSMUX_CONPTY_DIR`
/// replaced?  An unknown build is not taken as one.
#[cfg(windows)]
pub(crate) fn windows10_inbox_host(build: Option<u32>, supplied_host: bool) -> bool {
    !supplied_host && build.is_some_and(|b| b < WIN32_INPUT_INBOX_MIN_BUILD)
}

/// `LEFT_CTRL_PRESSED` in a console `KEY_EVENT_RECORD`'s control key state.
#[cfg(windows)]
pub(crate) const LEFT_CTRL_PRESSED: u32 = 0x0008;

/// The win32 input mode record for Ctrl+<letter>, the form `send-keys
/// C-<letter>` has written since issue #305: the letter's virtual key, its
/// control character and `LEFT_CTRL_PRESSED`.  `None` for anything but an
/// ASCII letter, and for C-c, which keeps the interrupt path (raw 0x03 plus
/// the interrupt router, #338 and #579).
///
/// A typed Ctrl+<letter> takes the same record (see the C- arm of
/// `send_key_to_active`): the control byte alone is ambiguous to conhost's VT
/// input parser.  Measured on Windows 11 26200 (conhost 10.0.26100.5074) with a
/// record reader in the pane, the bytes of C-h, C-i, C-j and C-m arrived as
/// Ctrl+Backspace, Tab, Ctrl+Enter and Enter (so PSReadLine ran Ctrl+Enter for
/// a Ctrl+J it had a handler for), while this record arrived as the Ctrl+letter
/// for all 24 letters.  A VT input reader gets the very same control byte from
/// the record as from the byte (24 of 24 measured), so it is unaffected.
#[cfg(windows)]
pub(crate) fn ctrl_letter_win32_seq(c: char) -> Option<String> {
    if !c.is_ascii_alphabetic() || c.eq_ignore_ascii_case(&'c') {
        return None;
    }
    let vk = crate::platform::mouse_inject::char_to_vk(c);
    let scan = crate::platform::mouse_inject::vk_to_scan(vk);
    let u_char = (c.to_ascii_lowercase() as u16) & 0x1F;
    Some(win32_input_key_seq(vk, scan, u_char, LEFT_CTRL_PRESSED))
}
/// `SHIFT_PRESSED` in a console `KEY_EVENT_RECORD`'s control key state.
#[cfg(windows)]
pub(crate) const SHIFT_PRESSED: u32 = 0x0010;

/// Is this a key whose legacy VT encoding cannot carry the Ctrl modifier?
///
/// A terminal has no code for Ctrl + a digit.  tmux says so out loud: the
/// `standard_map` table in `input-keys.c` (lines 487 to 490) sends `C-1` as the
/// literal character `1`, `C-9` as `9`, `C-0` as `0`, and `C-2` as NUL, and
/// `input_key_vt10x` (line 524) is where the modifier is dropped.  The only way
/// out on a real terminal is the extended key form `CSI 27;5;49~` or `CSI 49;5u`
/// (`input_key_extended`, input-keys.c:425), and tmux only uses it when the pane
/// asked for it (`input_key`, input-keys.c:690).
///
/// psmux ports that table verbatim in [`ctrl_char_send_keys_byte`], which is
/// right for a pane that reads bytes and wrong for a pane that reads
/// `INPUT_RECORD`s: `C-1` reaches it as an unmodified `1`.  Measured against Far
/// Manager's drives menu, where `1` is the hotkey of the Temporary panel plugin
/// and Ctrl+1 toggles the disk type column, that is exactly issue #623's
/// "left pane opens temporary panel".
///
/// Space is in the set because Windows encodes Ctrl+Space, Ctrl+2 and
/// Ctrl+Shift+2 as the same NUL key record and
/// [`crate::config::fold_nul_to_ctrl_space`] folds them together, so they all
/// arrive here as `C-Space`.
#[cfg(windows)]
pub(crate) fn ctrl_modifier_is_lost_in_vt(c: char) -> bool {
    c.is_ascii_digit() || c == ' '
}

/// The win32 input mode form of Ctrl (+ Shift) + `c`, for a pane that reads
/// `INPUT_RECORD`s.
///
/// Measured under a bare pseudoconsole with a child in Far's own console mode
/// (`0x01B8`), one byte sequence at a time:
///
/// ```text
///   31                                  -> vk=0x31 ch=0x0031 ctrl=0x0000   (plain 1)
///   1b 5b 32 37 3b 35 3b 34 39 7e       -> no record at all                (CSI 27;5;49~)
///   1b 5b 34 39 3b 35 75                -> no record at all                (CSI 49;5u)
///   1b 5b 34 39 3b 32 3b 30 3b 31 3b 38 3b 31 5f
///                                       -> vk=0x31 ch=0x0000 ctrl=0x0008   (Ctrl+1)
/// ```
///
/// So neither xterm extended key format survives ConPTY, and win32 input mode
/// is the one encoding conhost turns back into a record with the modifier
/// intact.  It needs no negotiation: the pseudoconsole above was created with
/// no flags and parsed it anyway.
///
/// Returns `None` for every key whose VT encoding is already faithful, which is
/// everything except [`ctrl_modifier_is_lost_in_vt`].
#[cfg(windows)]
pub(crate) fn ctrl_key_win32_seq(c: char, shift: bool) -> Option<String> {
    if !ctrl_modifier_is_lost_in_vt(c) {
        return None;
    }
    let vk = crate::platform::mouse_inject::char_to_vk(c);
    if vk == 0 {
        return None;
    }
    let scan = crate::platform::mouse_inject::vk_to_scan(vk);
    let ctrl_state = LEFT_CTRL_PRESSED | if shift { SHIFT_PRESSED } else { 0 };
    Some(win32_input_key_seq(vk, scan, ctrl_digit_record_char(c, shift), ctrl_state))
}

/// The character a real keyboard puts in the record of Ctrl (+ Shift) + `c`
/// for the keys [`ctrl_key_win32_seq`] writes.  Measured with ToUnicodeEx on
/// the US layout (0409): Ctrl+Shift+6 is Ctrl+^ and carries 0x1E, the C0 code
/// tmux writes for C-^; every other Ctrl+digit and Ctrl+Shift+2 (Ctrl+@, NUL)
/// carry 0.  Ctrl+Space keeps the 0 it has always been written with.  Far and
/// PSReadLine dispatch on the virtual key, but a reader that takes the
/// character saw NUL for Ctrl+^.
#[cfg(windows)]
pub(crate) fn ctrl_digit_record_char(c: char, shift: bool) -> u16 {
    if shift && c == '6' { 0x1E } else { 0 }
}

/// Deliver Ctrl (+ Shift) + `c` to `p` as a real console key record when `p`
/// reads records and the VT encoding would have thrown the modifier away.
///
/// Returns true when the key was written here, so the caller skips the legacy
/// byte.  Writing both would deliver the key twice (issue #363).
///
/// The gate is [`crate::window_ops::detect_key_record_reader`]: a pane that
/// reads the VT bytes itself (nvim, opencode) would see a win32 sequence as
/// literal garbage, and a cooked shell keeps tmux's `standard_map` byte, so
/// nothing but a record reader changes behaviour.  It used to be
/// [`crate::window_ops::detect_record_reader`], which also demands
/// `ENABLE_MOUSE_INPUT` and so missed Far Manager with its mouse support off
/// (`0x01E8`): Ctrl+1 reached it as a bare `1` and opened the Temporary panel.
#[cfg(windows)]
pub(crate) fn write_ctrl_key_as_record(p: &mut crate::types::Pane, c: char, shift: bool) -> bool {
    use std::io::Write as _;
    let Some(seq) = ctrl_key_win32_seq(c, shift) else { return false };
    if !pane_host_parses_win32_input(p) {
        return false;
    }
    if !crate::window_ops::detect_key_record_reader(p) {
        return false;
    }
    let _ = p.writer.write_all(seq.as_bytes());
    let _ = p.writer.flush();
    // A win32 sequence latches this ConPTY: conhost stops dispatching a
    // dangling ESC as the Escape key, so a later bare 0x1b has to be written in
    // win32 form too (issue #588).  Far leans on Escape to close its menus.
    p.win32_input_latched = true;
    crate::debug_log::input_log(
        "ctrl-record",
        &format!("#623 Ctrl+{:?} shift={} as win32 record, pid={:?}", c, shift, p.child_pid),
    );
    true
}

/// The console record (virtual key, character, control key state) that a key
/// must reach a record reader as on a console host that does not parse win32
/// input mode, for the keys whose legacy byte that host turns into another key.
/// `None` for every other key.
///
/// Issue #1095.  Such a host (the inbox conhost of Windows 10 19045 never asks
/// for `CSI ?9001h`) parses tmux's bytes into records itself, and for these
/// keys it builds the wrong one, measured with a record reader in PSReadLine's
/// mode (`0x01E4`):
///
/// ```text
///   C-1, C-0        31 / 30      -> a plain 1 / 0, no Ctrl
///   C-Space         00           -> Ctrl+Shift+2
///   C-i             09           -> Tab, no Ctrl
///   C-j             0a           -> Ctrl+Enter
///   C-m             0d           -> Enter, no Ctrl
///   C-BSpace        08           -> Ctrl+H
///   S-Enter         1b 0d        -> Alt+Enter
/// ```
///
/// On a host that does parse win32 input mode these keys already go as a
/// record ([`write_ctrl_key_as_record`], the `send-keys` C-letter arm and the
/// Shift+Enter arm of [`write_enter_to_pane`]), and this table gives the same
/// record those write.
#[cfg(windows)]
pub(crate) fn legacy_host_key_record(name: &str) -> Option<(u16, u16, u32)> {
    if name.trim() != name {
        return None;
    }
    let (code, mods) = crate::config::parse_key_string(name)?;
    let ctrl_shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    match code {
        KeyCode::Char(c) if (mods == KeyModifiers::CONTROL || mods == ctrl_shift)
            && ctrl_modifier_is_lost_in_vt(c) =>
        {
            let vk = crate::platform::mouse_inject::char_to_vk(c);
            if vk == 0 {
                return None;
            }
            let shift = if mods.contains(KeyModifiers::SHIFT) { SHIFT_PRESSED } else { 0 };
            Some((vk, ctrl_digit_record_char(c, shift != 0), LEFT_CTRL_PRESSED | shift))
        }
        KeyCode::Char(c) if mods == KeyModifiers::CONTROL && legacy_host_misreads_ctrl_letter(c) => {
            let c = c.to_ascii_lowercase();
            Some((c.to_ascii_uppercase() as u16, (c as u16) & 0x1F, LEFT_CTRL_PRESSED))
        }
        // VK_BACK with the character a real Ctrl+Backspace carries.
        KeyCode::Backspace if mods == KeyModifiers::CONTROL => Some((0x08, 0x7F, LEFT_CTRL_PRESSED)),
        KeyCode::Enter if mods == KeyModifiers::SHIFT => Some((0x0D, 0x0D, SHIFT_PRESSED)),
        _ => None,
    }
}

/// The Ctrl+letters whose control byte the inbox conhost of 19045 parses into
/// another key for a record reader (see [`legacy_host_key_record`]).  Measured
/// for every letter but C-c: the other 22, C-h among them, arrive as their own
/// Ctrl+letter.
#[cfg(windows)]
fn legacy_host_misreads_ctrl_letter(c: char) -> bool {
    matches!(c.to_ascii_lowercase(), 'i' | 'j' | 'm')
}

/// Is this the host measured to misread the legacy byte of the keys in
/// [`legacy_host_key_record`]: the inbox conhost of a build before
/// [`WIN32_INPUT_INBOX_MIN_BUILD`]?  Issue #1095.  An unknown build, every
/// build from Windows 11 on and a host supplied with `PSMUX_CONPTY_DIR` keep
/// the bytes or records they had, whatever the pane's stream carried.  The
/// host is the one [`windows10_inbox_host`] names.
#[cfg(windows)]
pub(crate) fn legacy_host_misreads_key_bytes(build: Option<u32>, supplied_host: bool) -> bool {
    windows10_inbox_host(build, supplied_host)
}

/// Write `rec` ([`legacy_host_key_record`]) straight into `p`'s console with
/// `WriteConsoleInput`, when `p` reads key records and its host does not parse
/// win32 input mode.  Returns true when the key was written here, so the caller
/// skips its legacy byte.
///
/// Issue #1095.  This is the channel psmux already uses for the mouse records
/// of #597 and the paste of #684 on the same host, and a record written there
/// reaches the reader intact: measured on 19045 with the reader in Far's
/// (`0x01B8`) and PSReadLine's (`0x01E4`) mode, every key of the table above
/// arrived with its virtual key and modifiers.
#[cfg(windows)]
pub(crate) fn write_key_record_to_console(p: &mut crate::types::Pane, rec: (u16, u16, u32)) -> bool {
    if !legacy_host_misreads_key_bytes(win32_input_host_build(), pane_host_is_supplied())
        || pane_host_parses_win32_input(p)
        || !crate::window_ops::detect_key_record_reader(p)
    {
        return false;
    }
    if p.child_pid.is_none() {
        p.child_pid = crate::platform::mouse_inject::get_child_pid(&*p.child);
    }
    let Some(pid) = p.child_pid else { return false };
    let (vk, uchar, ctrl_state) = rec;
    let ok = crate::platform::mouse_inject::send_key_record(pid, vk, uchar, ctrl_state);
    crate::debug_log::input_log(
        "console-key-record",
        &format!("#1095 vk=0x{:02X} ch=0x{:04X} cs=0x{:X} into the console, pid={} ok={}", vk, uchar, ctrl_state, pid, ok),
    );
    ok
}

/// [`write_key_record_to_console`] for the key `name`, into the pane that
/// `send_text_to_active` would write to (a focused floating pane first).  The
/// scriptable `send-keys` arms call it before they write a legacy byte.
/// Synchronized input keeps the bytes: they go to every pane, and this writes
/// to one.
#[cfg(windows)]
pub fn write_key_record_to_active(app: &mut AppState, name: &str) -> bool {
    let Some(rec) = legacy_host_key_record(name) else { return false };
    if app.sync_input || !input_target_accepts_input(app) {
        return false;
    }
    let win = &mut app.windows[app.active_idx];
    if let Some(fi) = win.floating_focus {
        if let Some(fp) = win.floating.get_mut(fi) {
            return write_key_record_to_console(&mut fp.pane, rec);
        }
    }
    match active_pane_mut(&mut win.root, &win.active_path) {
        Some(p) if !p.dead => write_key_record_to_console(p, rec),
        _ => false,
    }
}

/// Recognize named Enter keys before their modifiers become legacy bytes.
pub(crate) fn enter_key_modifiers(name: &str) -> Option<KeyModifiers> {
    // Quoted send-keys tokens containing surrounding whitespace are text (#490).
    if name.trim() != name {
        return None;
    }
    let (code, mods) = crate::config::parse_key_string(name)?;
    (code == KeyCode::Enter).then_some(mods)
}

/// Deliver Enter using this pane's protocol. Callers own targeting and mode
/// handling; literal input never comes here.
fn write_enter_to_pane(p: &mut Pane, mods: KeyModifiers, xterm: bool) {
    if p.dead || !p.accepts_input() {
        return;
    }
    if let Some(bytes) = pane_extended_key_bytes(p, xterm, KeyCode::Enter, mods) {
        write_pane_input(p, &bytes);
        crate::debug_log::input_log("extended-key",
            &format!("Enter {:?} as {:?} pid={:?}", mods, String::from_utf8_lossy(&bytes), p.child_pid));
        return;
    }
    #[cfg(windows)]
    {
        if mods == KeyModifiers::SHIFT
            && pane_host_parses_win32_input(p)
            && crate::window_ops::detect_key_record_reader(p)
        {
            let scan = crate::platform::mouse_inject::vk_to_scan(0x0D);
            let seq = win32_input_key_seq(0x0D, scan, 0x0D, SHIFT_PRESSED);
            write_pane_input(p, seq.as_bytes());
            p.win32_input_latched = true;
            crate::debug_log::input_log("enter-record",
                &format!("Shift+Enter as Win32 record, pid={:?}", p.child_pid));
            return;
        }
        // Issue #1095: a host without win32 input mode makes Alt+Enter of the
        // legacy ESC CR, so a record reader gets the record itself.
        if mods == KeyModifiers::SHIFT && write_key_record_to_console(p, (0x0D, 0x0D, SHIFT_PRESSED)) {
            return;
        }
        // Preserve native Ctrl+Enter delivery, including its LF payload (#409).
        if mods.contains(KeyModifiers::CONTROL) {
            if let Some(pid) = p.child_pid {
                if crate::platform::mouse_inject::send_modified_enter_event(
                    pid, true, mods.contains(KeyModifiers::ALT), mods.contains(KeyModifiers::SHIFT),
                ) {
                    return;
                }
            }
        }
    }
    if let Some(bytes) = encode_key_event(&KeyEvent::new(KeyCode::Enter, mods)) {
        write_pane_input(p, &bytes);
    }
}

/// `ENHANCED_KEY` in a console `KEY_EVENT_RECORD`'s control key state: the
/// arrows and the navigation block, which Windows Terminal flags as such.
#[cfg(windows)]
pub(crate) const ENHANCED_KEY: u32 = 0x0100;
/// `LEFT_ALT_PRESSED` in a console `KEY_EVENT_RECORD`'s control key state.
#[cfg(windows)]
pub(crate) const LEFT_ALT_PRESSED: u32 = 0x0002;

/// The key a complete VT named key sequence stands for, as the virtual key,
/// the character and the control key state of the console record Windows
/// Terminal would have sent for it.  `None` for anything that is not exactly
/// one such sequence (text, a paste, a mouse report, a lone `ESC`).
///
/// The sequences are the ones psmux itself writes for a named key, which are
/// tmux's `input_key_defaults` (input-keys.c): `CSI A..D H F`, their DECCKM
/// `SS3` forms, `CSI n ~` for the editing block and F5..F12, `SS3 P..S` for
/// F1..F4, `CSI Z`, and the xterm modified forms `CSI 1;m x` and `CSI n;m ~`
/// with `m` = 1 + Shift + 2 Alt + 4 Ctrl.
#[cfg(windows)]
pub(crate) fn named_key_record(seq: &[u8]) -> Option<(u16, u16, u32)> {
    fn cursor_vk(c: u8) -> Option<u16> {
        Some(match c {
            b'A' => 0x26, // VK_UP
            b'B' => 0x28, // VK_DOWN
            b'C' => 0x27, // VK_RIGHT
            b'D' => 0x25, // VK_LEFT
            b'H' => 0x24, // VK_HOME
            b'F' => 0x23, // VK_END
            _ => return None,
        })
    }
    fn pf_vk(c: u8) -> Option<u16> {
        Some(match c {
            b'P' => 0x70, b'Q' => 0x71, b'R' => 0x72, b'S' => 0x73, // VK_F1..VK_F4
            _ => return None,
        })
    }
    fn tilde_vk(n: u32) -> Option<(u16, bool)> {
        Some(match n {
            2 => (0x2D, true),  // VK_INSERT
            3 => (0x2E, true),  // VK_DELETE
            5 => (0x21, true),  // VK_PRIOR
            6 => (0x22, true),  // VK_NEXT
            15 => (0x74, false), 17 => (0x75, false), 18 => (0x76, false),
            19 => (0x77, false), 20 => (0x78, false), 21 => (0x79, false),
            23 => (0x7A, false), 24 => (0x7B, false), // VK_F5..VK_F12
            _ => return None,
        })
    }
    fn mods(m: u32) -> Option<u32> {
        if !(2..=8).contains(&m) {
            return None;
        }
        let b = m - 1;
        Some(
            if b & 1 != 0 { SHIFT_PRESSED } else { 0 }
                | if b & 2 != 0 { LEFT_ALT_PRESSED } else { 0 }
                | if b & 4 != 0 { LEFT_CTRL_PRESSED } else { 0 },
        )
    }
    fn num(s: &[u8]) -> Option<u32> {
        if s.is_empty() || s.len() > 3 || !s.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(s).ok()?.parse().ok()
    }

    if seq.len() < 3 || seq[0] != 0x1b {
        return None;
    }
    let last = *seq.last()?;
    match seq[1] {
        b'O' if seq.len() == 3 => {
            if let Some(vk) = cursor_vk(last) {
                return Some((vk, 0, ENHANCED_KEY));
            }
            pf_vk(last).map(|vk| (vk, 0, 0))
        }
        b'[' => {
            let params = &seq[2..seq.len() - 1];
            if params.is_empty() {
                if last == b'Z' {
                    return Some((0x09, 0x09, SHIFT_PRESSED)); // VK_TAB, Shift+Tab
                }
                return cursor_vk(last).map(|vk| (vk, 0, ENHANCED_KEY));
            }
            let mut it = params.splitn(2, |&b| b == b';');
            let first = num(it.next()?)?;
            let modifier = match it.next() {
                Some(m) => Some(mods(num(m)?)?),
                None => None,
            };
            if last == b'~' {
                let (vk, enhanced) = tilde_vk(first)?;
                let cs = modifier.unwrap_or(0) | if enhanced { ENHANCED_KEY } else { 0 };
                return Some((vk, 0, cs));
            }
            // `CSI 1;m x` only: an unmodified key never carries the `1;`.
            if first != 1 {
                return None;
            }
            let m = modifier?;
            if let Some(vk) = cursor_vk(last) {
                return Some((vk, 0, m | ENHANCED_KEY));
            }
            pf_vk(last).map(|vk| (vk, 0, m))
        }
        _ => None,
    }
}

/// Deliver a named key (an arrow, Home, End, the editing block, a function
/// key, Shift+Tab, any of them modified) to a pane that reads VT input as the
/// win32 input mode record Windows Terminal sends for it, instead of as its VT
/// bytes.  Returns true when the key was written here.
///
/// Issue #729.  A pane's conhost does not parse the VT bytes psmux writes when
/// the child reads VT input (`ENABLE_VIRTUAL_TERMINAL_INPUT`): it hands them
/// over one character record each.  A plain VT reader cannot tell, because
/// the characters come back out as the same bytes.  A child that ALSO asked
/// its console for win32 input mode (`CSI ?9001h`, which Ink based TUIs such
/// as dsh-TUI and Claude Code do on Windows) reads every record in that form,
/// so the Up arrow arrived as three keys, `ESC[0;0;27;1;0;1_`,
/// `ESC[0;0;91;1;0;1_`, `ESC[0;0;65;1;0;1_`: a lone Escape, then `[` and `A`
/// typed as text.  Windows Terminal never shows this, because conhost asks
/// its terminal for win32 input mode at startup (it writes `CSI ?9001h` to
/// psmux too) and the terminal answers every key with a real record, which
/// that child reads as one `ESC[38;72;0;1;256;1_`.
///
/// Measured under a bare pseudoconsole, a VT reader WITHOUT win32 input mode
/// gets exactly the bytes psmux used to write for each of these keys from the
/// record form, modifiers included, and conhost applies DECCKM itself
/// (`ESC O A` when the child set `CSI ?1h`).  So the substitution changes
/// nothing for such a child and repairs the one that asked for records.
///
/// Record readers are left on the VT bytes: conhost parses those into the same
/// records already, and Far, PSReadLine and crossterm apps are measured on that
/// path.  A win32 sequence latches the ConPTY (issue #588), so the latch is
/// recorded for the lone `ESC` repair in [`write_pane_input`].
#[cfg(windows)]
fn write_named_key_as_record(p: &mut crate::types::Pane, bytes: &[u8]) -> bool {
    use std::io::Write as _;
    let Some((vk, uchar, ctrl_state)) = named_key_record(bytes) else { return false };
    // Issue #845: only a host that asked for win32 input mode parses the
    // record; any other host gets the VT bytes, exactly as 3.3.8 and tmux.
    if !pane_host_parses_win32_input(p) {
        return false;
    }
    if !crate::window_ops::pane_reads_vt_bytes(p) {
        return false;
    }
    let scan = crate::platform::mouse_inject::vk_to_scan(vk);
    let seq = win32_input_key_seq(vk, scan, uchar, ctrl_state);
    let _ = p.writer.write_all(seq.as_bytes());
    let _ = p.writer.flush();
    p.win32_input_latched = true;
    crate::debug_log::input_log(
        "named-key-record",
        &format!("#729 {:?} as win32 record vk=0x{:02X} cs=0x{:X} pid={:?}",
            String::from_utf8_lossy(bytes), vk, ctrl_state, p.child_pid),
    );
    true
}

/// Write key bytes into ONE pane's ConPTY input pipe.
///
/// Every key psmux delivers to a pane goes through here so the one byte that
/// stopped being self-sufficient gets repaired: a LONE `ESC` on a pane whose
/// ConPTY psmux has already switched into win32 input mode (`Pane::
/// win32_input_latched`).
///
/// Issue #588. Writing a win32 input mode sequence — which `send-keys
/// C-<letter>` must do for issue #305 — permanently changes how conhost's input
/// parser treats the END of a write on that ConPTY: it concludes the terminal
/// speaks win32 input mode and stops dispatching a dangling `ESC` as the Escape
/// key, holding it as the possible start of a longer sequence instead.  So a
/// bare `0x1b` written afterwards never arrives: measured under a bare
/// pseudoconsole, three `1b` bytes after one win32 sequence produced no key at
/// all, and the next typed `a` came out as Alt+A because the held ESC fused
/// with it.  The same key written AS a win32 sequence arrives as `key=Escape`.
///
/// The substitution is deliberately limited to a payload that is EXACTLY one
/// ESC byte: that is the only dangling-ESC write psmux makes.  Everything else
/// it sends is either a complete escape sequence or plain text, and is passed
/// through untouched — as is every byte on a pane that was never latched.
pub(crate) fn write_pane_input(p: &mut crate::types::Pane, bytes: &[u8]) {
    use std::io::Write as _;
    #[cfg(windows)]
    {
        if write_named_key_as_record(p, bytes) {
            return;
        }
        if bytes == b"\x1b"
            && win32_key_record_allowed(pane_host_parses_win32_input(p), p.win32_input_latched)
        {
            const VK_ESCAPE: u16 = 0x1B;
            let scan = crate::platform::mouse_inject::vk_to_scan(VK_ESCAPE);
            let seq = win32_input_key_seq(VK_ESCAPE, scan, VK_ESCAPE, 0);
            let _ = p.writer.write_all(seq.as_bytes());
            let _ = p.writer.flush();
            return;
        }
        if let Some((vk, uchar, ctrl_state)) = meta_key_record(bytes) {
            if meta_key_needs_record(bytes, p.win32_input_latched) && pane_host_parses_win32_input(p) {
                let scan = crate::platform::mouse_inject::vk_to_scan(vk);
                let mut seq = win32_input_key_seq(vk, scan, uchar, ctrl_state);
                if bytes == b"\x1b\x1b" {
                    // Two Escape records (see meta_key_record).
                    seq = seq.repeat(2);
                }
                let _ = p.writer.write_all(seq.as_bytes());
                let _ = p.writer.flush();
                p.win32_input_latched = true;
                crate::debug_log::input_log(
                    "meta-key-record",
                    &format!("{:02X?} as win32 record vk=0x{:02X} cs=0x{:X}", bytes, vk, ctrl_state),
                );
                return;
            }
        }
    }
    let _ = p.writer.write_all(bytes);
    let _ = p.writer.flush();
}

/// The win32 input mode record for a two byte META key, `ESC` + one byte,
/// that conhost's input parser loses when it arrives as VT bytes.  `None` for
/// every other payload.
///
/// Measured with a VT input reader in the pane (`send-keys`, legacy mode):
///
/// ```text
///                 fresh ConPTY     after a win32 record latched it (#588)
///   1b 00         1b               1b            (M-C-Space: NUL dropped)
///   1b 5b         1b 5b            nothing       (M-[)
///   1b 4f         1b 4f            nothing       (M-O)
///   1b 1b         1b 1b            nothing       (M-Escape, C-M-[)
///   1b 61         1b 61            1b 61         (M-a: fine either way)
/// ```
///
/// conhost reads `ESC [`, `ESC O` and `ESC ESC` as the start of a longer
/// sequence once latched and holds them, and never passes a NUL after ESC.
/// The same key as an Alt (+ Ctrl) record arrives intact, conhost writing the
/// meta prefix itself, which is also what a record reading pane wants.  The
/// bytes are tmux's: input_key_vt10x writes the meta prefix, then the key
/// (`standard_map` NUL for C-Space, ESC for C-[).
#[cfg(windows)]
pub(crate) fn meta_key_record(bytes: &[u8]) -> Option<(u16, u16, u32)> {
    if bytes.len() != 2 || bytes[0] != 0x1b {
        return None;
    }
    match bytes[1] {
        0x00 => Some((0x20, 0, LEFT_CTRL_PRESSED | LEFT_ALT_PRESSED)), // VK_SPACE
        // VK_ESCAPE, written TWICE by write_pane_input: an Alt+Escape record
        // reached a VT reader as nothing at all, two Escape records arrive
        // as the two bytes.
        0x1b => Some((0x1B, 0x1b, 0)),
        b @ (b'[' | b'O') => {
            let vk = crate::platform::mouse_inject::char_to_vk(b as char);
            if vk == 0 {
                return None;
            }
            let shift = if (b as char).is_ascii_uppercase() { SHIFT_PRESSED } else { 0 };
            Some((vk, b as u16, LEFT_ALT_PRESSED | shift))
        }
        _ => None,
    }
}

/// Does the meta key `bytes` ([`meta_key_record`]) need the record form on a
/// pane whose ConPTY is (`latched`) or is not yet in win32 input mode?  The
/// NUL is lost on any ConPTY; the sequence introducers only once latched, so
/// an unlatched pane keeps the plain bytes it has always had.
#[cfg(windows)]
pub(crate) fn meta_key_needs_record(bytes: &[u8], latched: bool) -> bool {
    match bytes {
        [0x1b, 0x00] => true,
        [0x1b, b'[' | b'O' | 0x1b] => latched,
        _ => false,
    }
}

/// The extended key mode (0, 1 or 2) the application in `p` asked for, read
/// from the LIVE parser so copy mode's frozen snapshot does not hide it.
pub(crate) fn pane_extended_keys_mode(p: &crate::types::Pane) -> u8 {
    p.live_parser()
        .lock()
        .map(|parser| parser.screen().extended_keys_mode())
        .unwrap_or(0)
}

/// The bytes `code` + `mods` must reach `p` as because the pane is in an
/// extended key mode, or `None` to keep the legacy bytes (issue #860, tmux
/// input-keys.c `input_key`).
///
/// Only a pane that reads its input as VT bytes takes the extended form.  A
/// pane that reads console records (PSReadLine, Far) cannot reassemble a
/// `CSI 27;5;32~` out of the character records conhost hands it, and an
/// `extended-keys always` server puts every pane in mode 1, so such a pane
/// keeps the legacy path and its win32 record repairs (#623).
pub(crate) fn pane_extended_key_bytes(
    p: &mut crate::types::Pane,
    xterm: bool,
    code: KeyCode,
    mods: KeyModifiers,
) -> Option<Vec<u8>> {
    let mode = pane_extended_keys_mode(p);
    let bytes = crate::extended_keys::encode(mode, xterm, code, mods)?;
    pane_takes_extended_bytes(p).then_some(bytes)
}

/// Only a pane reading VT input takes an extended sequence; see
/// [`pane_extended_key_bytes`].
///
/// Issue #1116: nor does any pane under the Windows 10 inbox conhost.  That
/// host's input parser knows neither `CSI 27;m;k~` nor `CSI k;m u` and drops
/// both: measured on 19045 with a raw mode node child in mode 2, C-a, M-a,
/// C-1, S-Enter and C-BSpace all read as nothing, in either format, while
/// `CSI 1;5D` arrived.  There the legacy bytes are the only ones a program
/// can read.  A host supplied with `PSMUX_CONPTY_DIR` (OpenConsole) passes
/// both forms.
fn pane_takes_extended_bytes(p: &mut crate::types::Pane) -> bool {
    #[cfg(windows)]
    {
        !windows10_inbox_host(win32_input_host_build(), pane_host_is_supplied())
            && crate::window_ops::pane_reads_vt_bytes(p)
    }
    #[cfg(not(windows))]
    {
        let _ = p;
        true
    }
}

/// [`pane_extended_key_bytes`] for a key NAME (`C-Space`, `M-a`, `S-Enter`),
/// the form send-keys and the attached client hand the server.  A name is
/// never AltGr text, so `C-M-[` is the chord ([`crate::extended_keys::encode_name`]).
pub(crate) fn pane_extended_named_key_bytes(
    p: &mut crate::types::Pane,
    xterm: bool,
    name: &str,
) -> Option<Vec<u8>> {
    let mode = pane_extended_keys_mode(p);
    if mode == 0 {
        return None;
    }
    let (code, mods) = crate::config::parse_key_string(name)?;
    let bytes = crate::extended_keys::encode_name(mode, xterm, code, mods)?;
    pane_takes_extended_bytes(p).then_some(bytes)
}

/// [`pane_extended_named_key_bytes`] for the pane that `send_text_to_active`
/// writes to (a focused floating pane first, as in
/// [`mark_win32_input_latched`]).  Used by the `send-keys` token loop.
pub fn active_extended_named_key_bytes(app: &mut AppState, name: &str) -> Option<Vec<u8>> {
    let xterm = crate::server::options::extended_keys_format_is_xterm(app);
    let win = &mut app.windows[app.active_idx];
    if let Some(fi) = win.floating_focus {
        if let Some(fp) = win.floating.get_mut(fi) {
            return pane_extended_named_key_bytes(&mut fp.pane, xterm, name);
        }
    }
    let p = active_pane_mut(&mut win.root, &win.active_path)?;
    pane_extended_named_key_bytes(p, xterm, name)
}

/// Record that psmux has just written a win32 input mode sequence to the panes
/// that `send_text_to_active` routes to, so `write_pane_input` knows their
/// ConPTYs can no longer take a bare `ESC` (issue #588).
///
/// The routing is mirrored from `send_text_to_active` rather than reusing
/// `for_each_receiving_pane`, because a focused FLOATING pane receives the key
/// instead of the tiled active pane and it is that pane's ConPTY that gets
/// latched.
pub fn mark_win32_input_latched(app: &mut AppState) {
    // Nothing was written to an input-off pane (`input_target_accepts_input`),
    // so its ConPTY is exactly as latched as it was.
    if !input_target_accepts_input(app) {
        return;
    }
    {
        let win = &mut app.windows[app.active_idx];
        if let Some(fi) = win.floating_focus {
            if let Some(fp) = win.floating.get_mut(fi) {
                fp.pane.win32_input_latched = true;
                return;
            }
        }
    }
    if app.sync_input {
        fn mark_all(node: &mut Node) {
            match node {
                Node::Leaf(p) if !p.accepts_input() => {}
                Node::Leaf(p) => p.win32_input_latched = true,
                Node::Split { children, .. } => { for c in children { mark_all(c); } }
            }
        }
        mark_all(&mut app.windows[app.active_idx].root);
    } else {
        let win = &mut app.windows[app.active_idx];
        if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
            p.win32_input_latched = true;
        }
    }
}

/// [`pane_host_parses_win32_input`] for the pane that `send_text_to_active`
/// would write to (a focused floating pane first, as in
/// [`mark_win32_input_latched`]).  Issue #845: the scriptable `send-keys`
/// paths that write a win32 record through `send_text_to_active` check it.
#[cfg(windows)]
pub fn active_pane_host_parses_win32_input(app: &mut AppState) -> bool {
    let win = &mut app.windows[app.active_idx];
    if let Some(fi) = win.floating_focus {
        if let Some(fp) = win.floating.get(fi) {
            return pane_host_parses_win32_input(&fp.pane);
        }
    }
    match active_pane_mut(&mut win.root, &win.active_path) {
        Some(p) => pane_host_parses_win32_input(p),
        None => false,
    }
}

/// Does the pane that `send_text_to_active` would write to read `INPUT_RECORD`s?
/// Same classifier as [`write_ctrl_key_as_record`].
///
/// Routing mirrors [`mark_win32_input_latched`]: a focused FLOATING pane takes
/// the key instead of the tiled active pane.  Used by the scriptable
/// `send-keys` path, which has an `AppState` rather than a pane in hand.
#[cfg(windows)]
pub fn active_pane_is_record_reader(app: &mut AppState) -> bool {
    {
        let win = &mut app.windows[app.active_idx];
        if let Some(fi) = win.floating_focus {
            if let Some(fp) = win.floating.get_mut(fi) {
                return crate::window_ops::detect_key_record_reader(&mut fp.pane);
            }
        }
    }
    let win = &mut app.windows[app.active_idx];
    match active_pane_mut(&mut win.root, &win.active_path) {
        Some(p) => crate::window_ops::detect_key_record_reader(p),
        None => false,
    }
}

/// A printable text keystroke on the INTERACTIVE input route (drives
/// `#{pane_last_text_input}`). Excludes control codes and any Ctrl/Alt-modified
/// key, so navigation, shortcuts, Enter, Tab, etc. don't count. Shift is fine
/// (capitals).
pub(crate) fn is_text_input_key(key: &KeyEvent) -> bool {
    matches!(
        key.code,
        KeyCode::Char(c)
            if !c.is_control()
                && !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT)
    )
}

/// True when this key event represents plain Ctrl+C (or raw ETX / 0x03)
/// without Alt modifiers. Used to keep interrupt behavior on Windows.
pub(crate) fn is_ctrl_c_key_event(key: &KeyEvent) -> bool {
    match key.code {
        KeyCode::Char(c) => {
            (key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT)
                && c.eq_ignore_ascii_case(&'c'))
                || (!key.modifiers.contains(KeyModifiers::ALT) && c == '\u{0003}')
        }
        _ => false,
    }
}

/// The `select-pane -d` gate (tmux `PANE_INPUTOFF`) for the pane that input
/// for the PROGRAM goes to: the focused floating pane when there is one, else
/// the active tiled pane.  Every `*_to_active` entry point asks this once,
/// after its mode routing (copy mode, its prompts, popups, menus) and before
/// it writes anything to a pane.
///
/// It decides the WHOLE key, synchronize-panes copies included, because that
/// is the shape of tmux's `window_pane_key` (window.c): a pane in a mode hands
/// the key to the mode, and otherwise
///
/// ```c
/// if (wp->fd == -1 || wp->flags & PANE_INPUTOFF)
///     return (0);
/// if (input_key_pane(wp, key, m) != 0) ...
/// if (options_get_number(wp->options, "synchronize-panes"))
///     window_pane_copy_key(wp, key);
/// ```
///
/// so a key for an input-off pane reaches neither it nor its synchronized
/// siblings, and `window_pane_copy_key` separately skips a sibling that is
/// input-off itself (see the sync walks, which test `Pane::accepts_input`).
///
/// It is deliberately not in the pane's writer: the server's replies to the
/// program's terminal queries (CPR, DA, OSC colours, focus reports) travel the
/// same writer and tmux never gates those.
pub(crate) fn input_target_accepts_input(app: &AppState) -> bool {
    let Some(win) = app.windows.get(app.active_idx) else { return true };
    if let Some(fp) = win.floating_focus.and_then(|fi| win.floating.get(fi)) {
        return fp.pane.accepts_input();
    }
    crate::tree::active_pane(&win.root, &win.active_path).is_none_or(|p| p.accepts_input())
}

/// [`input_target_accepts_input`] for the routes that write to the TILED
/// active pane whatever floating pane has focus (`forward_key_to_active`,
/// `send-prefix`, the more.com wheel Enter).
pub(crate) fn active_tiled_accepts_input(app: &AppState) -> bool {
    let Some(win) = app.windows.get(app.active_idx) else { return true };
    crate::tree::active_pane(&win.root, &win.active_path).is_none_or(|p| p.accepts_input())
}

/// Apply `f` to every pane that will RECEIVE the current interactive key --
/// every non-dead pane under sync-input, else the active pane if alive -- so the
/// route-signal timestamps match what's actually routed.  An input-off pane
/// receives nothing (`input_target_accepts_input`), so it is not stamped.
fn for_each_receiving_pane<F: FnMut(&mut Pane)>(app: &mut AppState, mut f: F) {
    if !active_tiled_accepts_input(app) {
        return;
    }
    let sync = app.sync_input;
    let win = &mut app.windows[app.active_idx];
    if sync {
        fn walk<F: FnMut(&mut Pane)>(node: &mut Node, f: &mut F) {
            match node {
                Node::Leaf(p) if !p.dead && p.accepts_input() => f(p),
                Node::Leaf(_) => {}
                Node::Split { children, .. } => { for c in children { walk(c, f); } }
            }
        }
        walk(&mut win.root, &mut f);
    } else if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
        if !p.dead {
            f(p);
        }
    }
}

/// Stamp the INTERACTIVE-route signals for input that arrived from an attached
/// client rather than from `send-keys`.
///
/// The signals are recorded where `forward_key_to_active` runs, but an attached
/// client does not run it: the client forwards its keystrokes to the server as
/// `send-text` / `send-key` control commands, and the server writes them to the
/// pty. So `#{pane_last_special_key}`, `_ms` and `#{pane_last_text_input}` were
/// empty for every real user of an attached session, in every path that can read
/// them, including the status bar the user is looking at.
///
/// The injected route stays unstamped, as documented: `send-keys` arrives as
/// CtrlReq::SendKeys (plural), a different message that does not call these.
pub fn stamp_interactive_text(app: &mut AppState) {
    let now = Instant::now();
    for_each_receiving_pane(app, |p| p.last_text_input = Some(now));
}

/// Same, for a non-text key forwarded by an attached client. `name` is the
/// canonical bind-key spelling the client already sends (Escape, Enter, Up, F9,
/// C-c, M-a, ...). A single-character payload is ordinary typing, so it is
/// recorded as text input to match `is_text_input_key`.
pub fn stamp_interactive_key(app: &mut AppState, name: &str) {
    if name.chars().count() == 1 {
        stamp_interactive_text(app);
        return;
    }
    // Report the CANONICAL bind-key spelling, not the client's wire spelling.
    // The client sends "esc" and "enter"; the documented value of
    // #{pane_last_special_key} is the bind-key name, "Escape" and "Enter", which
    // is what the local route produces via format_key_binding. Round-tripping the
    // wire name through the product's own key tables keeps the two routes
    // identical instead of hand-maintaining a second spelling.
    let canonical = crate::config::parse_key_name(name)
        .map(|(code, mods)| crate::config::format_key_binding(&(code, mods)))
        .unwrap_or_else(|| name.to_string());
    let now = Instant::now();
    for_each_receiving_pane(app, |p| p.last_special_key = Some((now, canonical.clone())));
}

/// Bring a direct-scrolled pane back to its live screen when the attached
/// client types into it, the way Windows Terminal's `snapOnInput` does.
///
/// With `scroll-enter-copy-mode off` (#193) the wheel scrolls the pane's
/// parser without entering copy mode, and nothing else ever unscrolled it.
/// While the offset is above zero every new line bumps it (the vt100 grid
/// keeps a scrolled view anchored), so the prompt that an Enter produced
/// stayed out of sight and only wheeling all the way down came back.
///
/// Call it before the key is dispatched: only input headed for the program
/// counts.  A key that copy mode, a menu or a prompt consumes leaves the view
/// alone, a pane parked in copy mode keeps its snapshot's position, and a
/// focused floating pane (which the wheel never direct-scrolls) takes the key
/// without moving the pane underneath.  `send-keys` arrives as
/// CtrlReq::SendKeys and does not come here, so a script never moves the view.
///
/// Returns whether a view moved.  The caller owes the client a frame then: a
/// key the program does not echo changes no cell by itself, and the snapped
/// view would otherwise wait for the next dump-state poll.
pub fn snap_interactive_to_live(app: &mut AppState) -> bool {
    if !matches!(app.mode, Mode::Passthrough) {
        return false;
    }
    if app.windows.get(app.active_idx).is_some_and(|w| w.floating_focus.is_some()) {
        return false;
    }
    let mut snapped = false;
    for_each_receiving_pane(app, |p| {
        if p.copy_state.is_some() {
            return;
        }
        if let Ok(mut parser) = p.term.lock() {
            if parser.screen().scrollback() > 0 {
                parser.screen_mut().set_scrollback(0);
                snapped = true;
            }
        }
    });
    snapped
}

/// Deliver `key` in extended form to the receiving pane(s) of
/// [`forward_key_to_active`] that are in an extended key mode (issue #860).
/// Returns true when the key was fully delivered here.
///
/// With synchronized input every pane gets the key in its OWN mode: an
/// extended pane its extended bytes, any other pane the legacy bytes of
/// [`encode_key_event`].  When no receiving pane is extended nothing is
/// written and the caller's legacy path runs unchanged.
fn forward_extended_key(app: &mut AppState, key: &KeyEvent) -> bool {
    if crate::extended_keys::encode(2, true, key.code, key.modifiers).is_none() {
        // No mode changes this key (an arrow, a function key, plain text).
        return false;
    }
    let xterm = crate::server::options::extended_keys_format_is_xterm(app);
    let win = &mut app.windows[app.active_idx];
    if !app.sync_input {
        let Some(p) = active_pane_mut(&mut win.root, &win.active_path) else { return false };
        if p.dead {
            return false;
        }
        let Some(bytes) = pane_extended_key_bytes(p, xterm, key.code, key.modifiers) else { return false };
        write_pane_input(p, &bytes);
        crate::debug_log::input_log("extended-key",
            &format!("#860 {:?} {:?} as {:?} pid={:?}", key.code, key.modifiers,
                String::from_utf8_lossy(&bytes), p.child_pid));
        return true;
    }
    fn any_extended(node: &mut Node, xterm: bool, key: &KeyEvent) -> bool {
        match node {
            Node::Leaf(p) if !p.dead && p.accepts_input() =>
                pane_extended_key_bytes(p, xterm, key.code, key.modifiers).is_some(),
            Node::Leaf(_) => false,
            Node::Split { children, .. } => children.iter_mut().any(|c| any_extended(c, xterm, key)),
        }
    }
    fn write_each(node: &mut Node, xterm: bool, key: &KeyEvent, legacy: &[u8]) {
        match node {
            Node::Leaf(p) if !p.dead && p.accepts_input() => {
                match pane_extended_key_bytes(p, xterm, key.code, key.modifiers) {
                    Some(bytes) => write_pane_input(p, &bytes),
                    None => write_pane_input(p, legacy),
                }
            }
            Node::Leaf(_) => {}
            Node::Split { children, .. } => { for c in children { write_each(c, xterm, key, legacy); } }
        }
    }
    if !any_extended(&mut win.root, xterm, key) {
        return false;
    }
    let legacy = encode_key_event(key).unwrap_or_default();
    write_each(&mut win.root, xterm, key, &legacy);
    true
}

pub fn forward_key_to_active(app: &mut AppState, key: KeyEvent) -> io::Result<()> {
    // Record use of the INTERACTIVE input route as read-only route signals:
    // `#{pane_last_text_input}` (printable text) and, for every other key,
    // `#{pane_last_special_key}` / `_ms` (the last non-text key -- Esc, Enter,
    // arrows, function keys, Ctrl/Alt chords -- by canonical bind-key name).
    // This route is handle_key -> forward_key_to_active; the injected route
    // (send-keys / send-paste / send-text -> send_text_to_active) does NOT pass
    // here, so it never updates these signals. for_each_receiving_pane stamps
    // exactly the panes that will RECEIVE the key, so the timestamps match what
    // is actually routed.
    if is_text_input_key(&key) {
        let now = Instant::now();
        for_each_receiving_pane(app, |p| p.last_text_input = Some(now));
    } else {
        let now = Instant::now();
        let name = crate::config::format_key_binding(&(key.code, key.modifiers));
        for_each_receiving_pane(app, |p| p.last_special_key = Some((now, name.clone())));
    }

    // select-pane -d (tmux PANE_INPUTOFF): the key goes nowhere, not even to
    // synchronized siblings (`input_target_accepts_input`).  This route writes
    // to the TILED active pane, so that is the pane asked.  Checked before the
    // native injections below, which bypass the pane writer entirely.
    if !active_tiled_accepts_input(app) {
        return Ok(());
    }

    // Enter chooses its transport per receiving pane, including mixed sync input.
    if key.code == KeyCode::Enter {
        let xterm = crate::server::options::extended_keys_format_is_xterm(app);
        for_each_receiving_pane(app, |p| write_enter_to_pane(p, key.modifiers, xterm));
        return Ok(());
    }

    // Other keys retain their existing extended and native delivery paths.
    if forward_extended_key(app, &key) {
        return Ok(());
    }

    #[cfg(windows)]
    {
        // Ctrl+letter: inject via WriteConsoleInputW so ConPTY's VT parser
        // state is never touched.  Writing Win32 VT sequences to the pipe
        // leaves the parser buffering \x1b, which blocks subsequent ESC
        // delivery to apps like Neovim (#305, fixed for send-keys; this
        // fixes the live-keypress path).
        //
        // crossterm may report Ctrl+K two ways:
        //   1. KeyCode::Char('k') with KeyModifiers::CONTROL
        //   2. KeyCode::Char('\x0b') with NO modifiers (raw control byte)
        // We handle both variants here.
        if let KeyCode::Char(c) = key.code {
            let is_ctrl_c = is_ctrl_c_key_event(&key);
            let (inject_char, is_ctrl_letter) = if key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT)
                && c.is_ascii_alphabetic()
            {
                (c, true)
            } else if !key.modifiers.contains(KeyModifiers::ALT)
                && (c as u32) >= 0x01
                && (c as u32) <= 0x1A
            {
                // Raw control byte → map back to the letter (0x01='a', 0x0B='k', etc.)
                let letter = (c as u8 + b'a' - 1) as char;
                (letter, true)
            } else {
                (c, false)
            };

            if is_ctrl_letter {
                let ctrl_char = (inject_char.to_ascii_lowercase() as u8) & 0x1F;

                if app.sync_input {
                    let win = &mut app.windows[app.active_idx];
                    fn inject_ctrl_all(node: &mut Node, ch: char, raw: u8, is_ctrl_c: bool) {
                        match node {
                            Node::Leaf(p) if !p.dead && p.accepts_input() => {
                                // Ctrl+C: consult the interrupt router BEFORE writing the
                                // byte — when it decides "raw 0x03 only" it may strip
                                // PROCESSED_INPUT from the pane console so conhost hands
                                // the byte over as input instead of converting it into a
                                // console-wide CTRL_C_EVENT (which aborts a booting WSL
                                // launch, issue #579). Writing first loses that race.
                                #[cfg(windows)]
                                let press = if is_ctrl_c {
                                    p.child_pid.map(|pid| crate::platform::mouse_inject::send_ctrl_c_event(pid, false))
                                } else { None };
                                let _ = p.writer.write_all(&[raw]);
                                let _ = p.writer.flush();
                                // Issue #1156: confirm conhost raised the one
                                // CTRL_C_EVENT from the byte, or raise it.
                                #[cfg(windows)]
                                if let Some(press) = press { press.byte_written(); }
                                #[cfg(windows)]
                                if !is_ctrl_c {
                                    if let Some(pid) = p.child_pid {
                                        crate::platform::mouse_inject::send_modified_key_event(pid, ch, true, false, false);
                                    }
                                }
                                crate::debug_log::input_log("ctrl-key",
                                    &format!("sync inject_ctrl char='{}' pid={:?}", ch, p.child_pid));
                            }
                            Node::Leaf(_) => {}
                            Node::Split { children, .. } => {
                                for child in children { inject_ctrl_all(child, ch, raw, is_ctrl_c); }
                            }
                        }
                    }
                    inject_ctrl_all(&mut win.root, inject_char, ctrl_char, is_ctrl_c);
                } else {
                    let win = &mut app.windows[app.active_idx];
                    if let Some(active) = active_pane_mut(&mut win.root, &win.active_path) {
                        if !active.dead {
                            // Same ordering as the sync arm above: router (and its
                            // possible PROCESSED_INPUT strip) before the byte (#579).
                            #[cfg(windows)]
                            let press = if is_ctrl_c {
                                active.child_pid.map(|pid| crate::platform::mouse_inject::send_ctrl_c_event(pid, false))
                            } else { None };
                            let _ = active.writer.write_all(&[ctrl_char]);
                            let _ = active.writer.flush();
                            #[cfg(windows)]
                            if let Some(press) = press { press.byte_written(); }
                            #[cfg(windows)]
                            if !is_ctrl_c {
                                if let Some(pid) = active.child_pid {
                                    crate::platform::mouse_inject::send_modified_key_event(pid, inject_char, true, false, false);
                                }
                            }
                            crate::debug_log::input_log("ctrl-key",
                                &format!("inject_ctrl char='{}' pid={:?}", inject_char, active.child_pid));
                        }
                    }
                }
                return Ok(());
            }
        }
    }

    let encoded = match encode_key_event(&key) {
        Some(bytes) => bytes,
        None => return Ok(()),
    };

    if app.sync_input {
        // Fan out to ALL panes in the current window
        let win = &mut app.windows[app.active_idx];
        fn write_all_panes(node: &mut Node, data: &[u8]) {
            match node {
                Node::Leaf(p) if !p.dead && p.accepts_input() => write_pane_input(p, data),
                Node::Leaf(_) => {}
                Node::Split { children, .. } => { for c in children { write_all_panes(c, data); } }
            }
        }
        write_all_panes(&mut win.root, &encoded);

    } else {
        let win = &mut app.windows[app.active_idx];
        if let Some(active) = active_pane_mut(&mut win.root, &win.active_path) {
            if !active.dead {
                write_pane_input(active, &encoded);
            }
        }
    }
    Ok(())
}

/// Minimum Windows build whose inbox conhost carries `ESC[200~` / `ESC[201~`
/// through a ConPTY INPUT pipe to the pane child (issue #684).
///
/// psmux writes the two markers into the pane's input pipe and the write always
/// reports success.  On Windows 10 19045 (inbox `conhost.exe` 10.0.19041.1) the
/// far side of that pipe removes exactly those twelve bytes and hands the child
/// the payload alone, so there is nothing for psmux to observe and the
/// "fall back when the brackets are stripped" strategy the comment in
/// [`send_paste_to_active`] describes can never fire.  The reporter measured it
/// with a standalone `CreatePseudoConsole` host and no psmux in the chain:
///
/// ```text
///   19045  input pipe          host wrote 28 bytes, child received 16, markers gone
///   19045  WriteConsoleInputW  host wrote 31 records, child received 31 bytes, markers intact
///   26200  input pipe          host wrote 28 bytes, child received 28 bytes, markers intact
///   26200  WriteConsoleInputW  host wrote 31 records, child received 31 bytes, markers intact
/// ```
///
/// Only those two builds are measured.  Everything between 19046 and 26199 is
/// unknown, so the constant borrows [`crate::ssh_input::CONPTY_MOUSE_MIN_BUILD`]'s
/// number rather than inventing one: 22523 is where psmux already draws the line
/// between the inbox conhost that cannot carry VT on the input pipe and the one
/// that can, for the mouse reports that travel the same channel in the same
/// direction.  If a build in the gap turns out to carry the markers, this is the
/// single number to move, and [`PASTE_INJECT_ENV`] lets a user on such a host
/// pin the answer without waiting for a release.
pub const PASTE_PIPE_BRACKET_MIN_BUILD: u32 = 22523;

/// Environment override for the [`PASTE_PIPE_BRACKET_MIN_BUILD`] gate.
///
/// `PSMUX_PASTE_INJECT=1` treats this host as one whose conhost strips the
/// markers, so a bracketed paste into a VT byte reader goes out as
/// `KEY_EVENT` records however new the build is.  `=0` pins the pipe route on
/// every build.  Unset keeps the build check.
///
/// `=1` opens the BUILD half of the gate only.  The `ENABLE_VIRTUAL_TERMINAL_INPUT`
/// requirement below is never bypassed, because a child that reads
/// `INPUT_RECORD`s cannot reassemble a VT sequence out of per character key
/// events and would show the markers as the literal characters `[200~`
/// (issue #98).  There is no override that can ask for that.
pub const PASTE_INJECT_ENV: &str = "PSMUX_PASTE_INJECT";

/// Parses [`PASTE_INJECT_ENV`] into an explicit yes/no.  Unset, empty or
/// unrecognised yields `None`, meaning "fall back to the build check", the same
/// shape as `ssh_input::forced_mouse_setting`.
pub fn forced_paste_injection() -> Option<bool> {
    let raw = std::env::var(PASTE_INJECT_ENV).ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// Which channel carries a paste into the pane child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteRoute {
    /// Write into the ConPTY input pipe, the route psmux has taken since #98.
    Pipe,
    /// Deliver as `KEY_EVENT` records with `WriteConsoleInputW`, the route the
    /// #74 era used and the only one that carries the markers on 19045.
    Inject,
}

/// Decide how a paste reaches the pane child.
///
/// Pure so the matrix can be pinned by unit tests on any host; the caller
/// supplies the three facts.
///
/// * `bracket` is false for a plain `paste-buffer` and for a child that never
///   asked for `?2004h`.  There are then no markers to protect, and the pipe
///   is both cheaper and safer (injection costs a `FreeConsole` /
///   `AttachConsole` round trip per paste, which #597 shows can fail).
/// * `child_reads_vt_bytes` is the #98 guard and is never overridden.
/// * `build` of `None` keeps the pipe, the same conservatism
///   `conpty_needs_mouse_record_bypass` applies to an unknown build.
/// * `supplied_host` is true when the pane runs under the console host the
///   user pointed `PSMUX_CONPTY_DIR` at.  The build number describes the inbox
///   conhost, not that host: on 19045 with OpenConsole 1.24 the pipe carries
///   the markers (measured on #597 with `PSMUX_PASTE_INJECT=0`, 502 bytes with
///   both markers, wide payload byte exact), so the cheaper route is right and
///   the build gate does not apply.  `PSMUX_PASTE_INJECT=1` still wins, for a
///   supplied host that turns out to strip them.
pub fn choose_paste_route(
    bracket: bool,
    build: Option<u32>,
    child_reads_vt_bytes: bool,
    forced: Option<bool>,
    supplied_host: bool,
) -> PasteRoute {
    if !bracket {
        return PasteRoute::Pipe;
    }
    if forced == Some(false) {
        return PasteRoute::Pipe;
    }
    if !child_reads_vt_bytes {
        return PasteRoute::Pipe;
    }
    if forced == Some(true) {
        return PasteRoute::Inject;
    }
    if supplied_host {
        return PasteRoute::Pipe;
    }
    match build {
        Some(b) if b < PASTE_PIPE_BRACKET_MIN_BUILD => PasteRoute::Inject,
        _ => PasteRoute::Pipe,
    }
}

/// Whether the panes of this process run under a user supplied console host
/// (`PSMUX_CONPTY_DIR`) rather than the inbox conhost.
#[cfg(windows)]
pub fn pane_host_is_supplied() -> bool {
    portable_pty::win::conpty_source() == portable_pty::win::ConPtySource::Directory
}

/// Send one pane's copy of a paste, over whichever channel
/// [`choose_paste_route`] picks.
///
/// A failed injection falls back to the pipe rather than dropping the paste:
/// text without markers is a worse paste, no text at all is a lost one.
#[cfg(windows)]
fn deliver_paste_to_pane(pane: &mut crate::types::Pane, text: &str, use_bracket: bool, normalize: bool) {
    let route = if use_bracket {
        let vt = crate::window_ops::pane_reads_vt_bytes(pane);
        let build = crate::ssh_input::windows_build_number();
        let forced = forced_paste_injection();
        let supplied = pane_host_is_supplied();
        let route = choose_paste_route(true, build, vt, forced, supplied);
        // Every input to the decision, because the bytes a pane receives look
        // the same on a host where both channels work and the only way to tell
        // which one carried them is this line.
        crate::debug_log::input_log(
            "paste",
            &format!(
                "route decision: vt_byte_reader={} build={:?} gate={} {}={:?} supplied_host={} -> {:?}",
                vt, build, PASTE_PIPE_BRACKET_MIN_BUILD, PASTE_INJECT_ENV, forced, supplied, route
            ),
        );
        route
    } else {
        PasteRoute::Pipe
    };
    if route == PasteRoute::Inject {
        if let Some(pid) = pane.child_pid {
            // The injection runs on the pane writer thread, in order with the
            // bytes queued before and after it, never on this (the server)
            // thread: see pane::spawn_pane_write_queue_with.  It encodes as
            // UTF-16 and normalises a line break to CR exactly as
            // write_paste_chunked does, so the child sees the same bytes
            // whichever route carried them, and a failed injection falls back
            // to the pipe there for whatever the console did not take.  The
            // outcome is logged there as `route=inject pid=.. ok=..`.
            let job = crate::pane::InjectPaste { pid, text: text.to_owned(), normalize };
            match pane.writer.queue_inject_paste(job) {
                Ok(()) => {
                    crate::debug_log::input_log(
                        "paste",
                        &format!("route=inject queued pid={} text_len={}", pid, text.len()),
                    );
                    return;
                }
                Err(_) => crate::debug_log::input_log(
                    "paste",
                    "route=inject wanted but the pane writer cannot carry it, using the pipe",
                ),
            }
        } else {
            crate::debug_log::input_log(
                "paste",
                "route=inject wanted but the pane has no child pid, using the pipe",
            );
        }
    } else {
        crate::debug_log::input_log(
            "paste",
            &format!("route=pipe bracket={} text_len={}", use_bracket, text.len()),
        );
    }
    write_paste_bytes(&mut pane.writer, text.as_bytes(), use_bracket, normalize);
}

/// Paste write with terminal / clipboard line ending normalisation.  See
/// [`write_paste_bytes`].
fn write_paste_chunked(writer: &mut dyn std::io::Write, text: &[u8], bracket: bool) {
    write_paste_bytes(writer, text, bracket, true)
}

/// Size of one slice a paste is handed to the pane writer in.
///
/// The pane writer (`pane::spawn_pane_write_queue`) copies every write into
/// its queue, so the paste is streamed through a buffer of this size rather
/// than normalised into a second full size copy first: the server holds the
/// paste once in the queue, never twice.
pub(crate) const PASTE_SLICE: usize = 64 * 1024;

/// [`write_paste_chunked`] with the line ending normalisation optional.
///
/// `normalize` is true for a paste that came from a terminal or the clipboard,
/// whose CRLF / LF line breaks must become the CR ConPTY reads as Enter.  It is
/// false for `paste-buffer`, which has already replaced every LF with its
/// separator the way cmd-paste-buffer.c:103 to :122 does, so whatever is left
/// (the LF of `-r`, a CR that was in the buffer) is what tmux would write and
/// must reach the pane unchanged (issue #719).
///
/// The whole paste is handed to `writer` at once, in [`PASTE_SLICE`] slices,
/// and this returns without waiting for the pane child to read any of it.
/// `writer` is the pane's queued writer (`pane::spawn_pane_write_queue`),
/// whose own thread performs the blocking pipe writes in order, so the server
/// loop is never held by a paste.  That is tmux's contract: cmd-paste-buffer.c
/// and window_pane_paste (window.c) `bufferevent_write` the whole paste into
/// the pane's non blocking bufferevent and return; libevent drains it as the
/// pty accepts it.
///
/// Until this change the loop below wrote 512 bytes and slept 5 ms after each
/// slice ON THE SERVER THREAD (96f3e89, for #74's 350 line pastes), so a
/// 132 KB paste froze every pane, every client and every CLI call for 1.4 s
/// and a 1.3 MB one for about 14 s, with CLI calls timing out.  The sleep
/// never paced the pipe either: the pane writer queue already decoupled the
/// two.  The back pressure that matters is the blocking pipe write on the
/// pane writer thread, which waits for conhost to take each slice, and
/// nothing is dropped without the sleep: 1.3 MB arrives byte exact in a raw
/// VT reader (tests\test_large_paste_no_server_stall.ps1), and 132 KB and
/// 1.3 MB pastes into PSReadLine and nvim arrive line exact.
///
/// The inject route (`deliver_paste_to_pane`, below build 22523 or with
/// PSMUX_PASTE_INJECT=1) does not come through here: it queues an
/// `InjectPaste` on the same pane writer, whose thread performs the
/// WriteConsoleInputW calls in order with these bytes.
///
/// The bytes are a single ordered run, `ESC[200~`, text, `ESC[201~`, written
/// in one call from the server thread, the only producer for this writer, so
/// nothing written to the pane later (a key typed after the paste) can land
/// inside the brackets or ahead of the paste.
fn write_paste_bytes(writer: &mut dyn std::io::Write, text: &[u8], bracket: bool, normalize: bool) {
    let (open, close): (&[u8], &[u8]) = if bracket { (b"\x1b[200~", b"\x1b[201~") } else { (b"", b"") };
    let _ = write_paste_parts(writer, open, text, close, normalize);
}

/// The pipe fallback for an injected paste the console did not take whole:
/// whatever of `ESC[200~` + `text` + `ESC[201~` lies past `consumed` (a byte
/// offset into that payload, see `pane::PasteInjectResult`) goes to `writer`,
/// the pane's raw input pipe, on the pane writer thread.  Nothing the console
/// already took is sent twice.  False when the pipe write failed.
pub(crate) fn write_paste_remainder(writer: &mut dyn std::io::Write, text: &str, consumed: usize, normalize: bool) -> bool {
    const OPEN: &[u8] = b"\x1b[200~";
    const CLOSE: &[u8] = b"\x1b[201~";
    let text = text.as_bytes();
    let open = &OPEN[consumed.min(OPEN.len())..];
    let t = consumed.saturating_sub(OPEN.len()).min(text.len());
    let c = consumed.saturating_sub(OPEN.len() + text.len()).min(CLOSE.len());
    write_paste_parts(writer, open, &text[t..], &CLOSE[c..], normalize)
}

/// `open`, `text` (line endings normalised when asked) and `close`, handed to
/// `writer` in [`PASTE_SLICE`] slices.  False once a write fails.
fn write_paste_parts(writer: &mut dyn std::io::Write, open: &[u8], text: &[u8], close: &[u8], normalize: bool) -> bool {
    // Append to the slice, handing each full slice to the writer.  False once
    // a write fails, which means the pane writer thread is gone (the pane is
    // closing) and the rest of the paste has nowhere to go.
    fn push(writer: &mut dyn std::io::Write, slice: &mut Vec<u8>, mut bytes: &[u8]) -> bool {
        while !bytes.is_empty() {
            let take = (PASTE_SLICE - slice.len()).min(bytes.len());
            slice.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if slice.len() >= PASTE_SLICE {
                let ok = writer.write_all(slice).is_ok();
                slice.clear();
                if !ok { return false; }
            }
        }
        true
    }
    let mut slice: Vec<u8> = Vec::with_capacity(PASTE_SLICE.min(open.len() + text.len() + close.len()));
    if !push(writer, &mut slice, open) { return false; }
    if !normalize {
        if !push(writer, &mut slice, text) { return false; }
    } else {
        // Normalize line endings to CR for ConPTY.  Clipboard text may arrive
        // with LF (\n) or CRLF (\r\n), but ConPTY's input parser expects CR
        // (\r) for Enter.  Bare LF is misinterpreted by PSReadLine, causing
        // multi-line pastes to appear in reverse order.  Runs over the whole
        // input, so a CRLF pair is one line break wherever the slices fall.
        let mut i = 0;
        let mut run = 0; // start of the current run of bytes copied as is
        while i < text.len() {
            let b = text[i];
            if b == b'\n' || (b == b'\r' && text.get(i + 1) == Some(&b'\n')) {
                if !push(writer, &mut slice, &text[run..i]) || !push(writer, &mut slice, b"\r") { return false; }
                i += if b == b'\r' { 2 } else { 1 };
                run = i;
            } else {
                i += 1;
            }
        }
        if !push(writer, &mut slice, &text[run..]) { return false; }
    }
    if !push(writer, &mut slice, close) { return false; }
    if !slice.is_empty() && writer.write_all(&slice).is_err() {
        return false;
    }
    let _ = writer.flush();
    true
}

/// Send pasted text to the active pane, wrapping in bracketed-paste
/// sequences (\x1b[200~ … \x1b[201~) when the child has enabled that mode.
/// This is the correct handler for `Event::Paste` (crossterm) and
/// drag-and-drop file paths, ensuring applications like Claude CLI can
/// distinguish paste/drop from typed input.
pub fn send_paste_to_active(app: &mut AppState, text: &str) -> io::Result<()> {
    send_paste_to_active_impl(app, text, true)
}

/// `paste-buffer -p`: the same delivery as [`send_paste_to_active`], brackets
/// only when the pane asked for `?2004h`, but the text goes out exactly as
/// given.  The caller has already applied the separator (issue #719).
pub fn send_paste_buffer_to_active(app: &mut AppState, text: &str) -> io::Result<()> {
    send_paste_to_active_impl(app, text, false)
}

fn send_paste_to_active_impl(app: &mut AppState, text: &str, normalize: bool) -> io::Result<()> {
    // In clock mode, any input exits back to passthrough
    if matches!(app.mode, Mode::ClockMode) {
        app.mode = Mode::Passthrough;
        return Ok(());
    }
    // In copy mode and its prompts, treat like regular text
    if app.mode.in_copy() {
        return send_text_to_active(app, text);
    }
    // select-pane -d: a paste is input like any key (tmux PANE_INPUTOFF).
    if !input_target_accepts_input(app) {
        return Ok(());
    }

    // Check if the child requested bracketed paste mode. A focused floating
    // pane is the one being pasted into, so it is the one to ask.
    let use_bracket = {
        let win = &app.windows[app.active_idx];
        let float_pane = win.floating_focus.and_then(|fi| win.floating.get(fi)).map(|fp| &fp.pane);
        if let Some(p) = float_pane.or_else(|| crate::tree::active_pane(&win.root, &win.active_path)) {
            if let Ok(parser) = p.term.lock() {
                let bp = parser.screen().bracketed_paste();
                crate::debug_log::input_log("paste", &format!("child bracketed_paste()={}", bp));
                bp
            } else {
                crate::debug_log::input_log("paste", "term lock failed");
                false
            }
        } else {
            crate::debug_log::input_log("paste", "no active pane");
            false
        }
    };
    crate::debug_log::input_log("paste", &format!("use_bracket={} text_len={} text_preview={:?}", use_bracket, text.len(), &text.chars().take(100).collect::<String>()));

    // On Windows, bracketed paste delivery is tricky:
    //
    // - ConPTY may strip \x1b[200~/201~ from the PTY input pipe (older Windows).
    // - WriteConsoleInputW can bypass ConPTY, but it sends each byte of the
    //   bracket sequence as a separate KEY_EVENT record.  Apps that read via
    //   ReadConsoleInputW (crossterm-based apps like Helix) cannot reassemble
    //   VT sequences from individual key events, so \x1b[200~ appears as the
    //   literal characters Esc [ 2 0 0 ~ in the editor (issue #98).
    // - Apps that read raw bytes via ReadFile (nvim via libuv) CAN parse the
    //   bracket sequences from console-injected KEY_EVENTs.
    //
    // Strategy: try the PTY pipe first with bracket markers.  This works on
    // newer Windows where ConPTY passes VT input through, and also works for
    // byte-stream readers (nvim).  If the child uses ReadConsoleInputW
    // (crossterm), ConPTY converts the VT bytes to KEY_EVENTs anyway, so the
    // brackets may still not be parsed -- but at least the text content
    // arrives correctly without stray visible bracket characters.
    //
    // Issue #684 replaced the unreachable half of that strategy.  The pipe
    // write reports success on the build where the markers are dropped, so
    // "fall back when they get stripped" had nothing to observe and never ran.
    // The decision is made up front instead, from the pane child's console
    // mode and the host's build number: see `choose_paste_route`.
    #[cfg(windows)]
    {
        // A focused floating pane takes the paste, the way it already takes
        // typed text and raw bytes (`send_text_to_active`,
        // `send_bytes_to_active`). This branch was missing, so Ctrl+V with a
        // float focused went into the shell of the tiled pane behind it while
        // everything typed went into the float. `sync_input` fans out over the
        // tiled panes, and a float is not one of them, so the float wins here
        // for the same reason it wins for a keystroke.
        {
            let win = &mut app.windows[app.active_idx];
            if let Some(fi) = win.floating_focus {
                if let Some(fp) = win.floating.get_mut(fi) {
                    deliver_paste_to_pane(&mut fp.pane, text, use_bracket, normalize);
                    return Ok(());
                }
            }
        }
        if app.sync_input {
            let win = &mut app.windows[app.active_idx];
            fn write_all_panes(node: &mut crate::types::Node, text: &str, bracket: bool, normalize: bool) {
                match node {
                    crate::types::Node::Leaf(p) if !p.accepts_input() => {}
                    crate::types::Node::Leaf(p) => {
                        deliver_paste_to_pane(p, text, bracket, normalize);
                    }
                    crate::types::Node::Split { children, .. } => {
                        for c in children { write_all_panes(c, text, bracket, normalize); }
                    }
                }
            }
            write_all_panes(&mut win.root, text, use_bracket, normalize);
        } else {
            let win = &mut app.windows[app.active_idx];
            if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                deliver_paste_to_pane(p, text, use_bracket, normalize);
            }
        }
    }

    // On non-Windows, use standard PTY pipe write with bracket sequences
    #[cfg(not(windows))]
    {
        if app.sync_input {
            let win = &mut app.windows[app.active_idx];
            fn write_paste_all_panes(node: &mut Node, text: &[u8], bracket: bool, normalize: bool) {
                match node {
                    Node::Leaf(p) if !p.accepts_input() => {}
                    Node::Leaf(p) => {
                        write_paste_bytes(&mut p.writer, text, bracket, normalize);
                    }
                    Node::Split { children, .. } => {
                        for c in children { write_paste_all_panes(c, text, bracket, normalize); }
                    }
                }
            }
            write_paste_all_panes(&mut win.root, text.as_bytes(), use_bracket, normalize);
        } else {
            let win = &mut app.windows[app.active_idx];
            if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
                write_paste_bytes(&mut p.writer, text.as_bytes(), use_bracket, normalize);
            }
        }
    }
    Ok(())
}

/// Write raw bytes (decoded from `send-keys -H`) to whichever pane would
/// receive input.
///
/// Valid UTF-8 is handed to `send_text_to_active` so every existing mode
/// (copy, popup, confirm, menu, synchronized input) keeps its semantics.  A
/// byte run that is not valid UTF-8 bypasses that and goes straight to the
/// pane: callers that chunk their input can split a multi-byte character
/// across two `send-keys` calls, and a lossy decode would corrupt it.
pub fn send_bytes_to_active(app: &mut AppState, bytes: &[u8]) -> io::Result<()> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return send_text_to_active(app, text);
    }
    // select-pane -d: `send-keys -H` is input too (tmux PANE_INPUTOFF).
    if !input_target_accepts_input(app) {
        return Ok(());
    }
    {
        let win = &mut app.windows[app.active_idx];
        if let Some(fi) = win.floating_focus {
            if let Some(fp) = win.floating.get_mut(fi) {
                let _ = fp.pane.writer.write_all(bytes);
                let _ = fp.pane.writer.flush();
                return Ok(());
            }
        }
    }
    if app.sync_input {
        let win = &mut app.windows[app.active_idx];
        fn write_all_panes(node: &mut Node, data: &[u8]) {
            match node {
                Node::Leaf(p) if !p.accepts_input() => {}
                Node::Leaf(p) => { let _ = p.writer.write_all(data); let _ = p.writer.flush(); }
                Node::Split { children, .. } => { for c in children { write_all_panes(c, data); } }
            }
        }
        write_all_panes(&mut win.root, bytes);
    } else {
        let win = &mut app.windows[app.active_idx];
        if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
            let _ = p.writer.write_all(bytes);
            let _ = p.writer.flush();
        }
    }
    Ok(())
}

pub fn send_text_to_active(app: &mut AppState, text: &str) -> io::Result<()> {
    // In clock mode, any input exits back to passthrough
    if matches!(app.mode, Mode::ClockMode) {
        app.mode = Mode::Passthrough;
        return Ok(());
    }
    // Route input to active overlay (so CLI send-keys can interact with overlays)
    if matches!(app.mode, Mode::PopupMode { .. }) {
        // Escape (\x1b alone) closes popup; other text goes to popup PTY
        if text == "\x1b" {
            app.mode = Mode::Passthrough;
            return Ok(());
        }
        if let Mode::PopupMode { ref mut popup_pane, .. } = app.mode {
            if let Some(ref mut pty) = popup_pane {
                let _ = pty.writer.write_all(text.as_bytes());
                let _ = pty.writer.flush();
            }
        }
        return Ok(());
    }
    if let Mode::ConfirmMode { ref command, key: confirm_key, default_yes, .. } = app.mode {
        // The first character answers, as one key would.
        if let Some(c) = text.chars().next() {
            let input = if c == '\r' { crate::confirm::ConfirmInput::Enter } else { crate::confirm::ConfirmInput::Char(c) };
            let yes = crate::confirm::is_yes(confirm_key, default_yes, input);
            let cmd = command.clone();
            app.mode = Mode::Passthrough;
            // Run it as confirm-respond and a key press do; the config
            // parser has no arm for kill-pane or split-window.
            if yes {
                let _ = execute_command_string(app, &cmd);
            }
        }
        return Ok(());
    }
    if matches!(app.mode, Mode::MenuMode { .. }) {
        // Escape closes menu; other text is ignored (menu is navigated via send-key)
        if text == "\x1b" {
            app.mode = Mode::Passthrough;
        }
        // send-keys Enter arrives as "\r": choose the selected item.
        if text == "\r" {
            return send_key_to_active(app, "enter");
        }
        return Ok(());
    }
    if matches!(app.mode, Mode::PaneChooser { .. }) {
        // Escape closes display-panes
        if text == "\x1b" {
            app.mode = Mode::Passthrough;
            return Ok(());
        }
        // In display-panes mode, handle digit selection
        for c in text.chars() {
            if c.is_ascii_digit() {
                let idx = c.to_digit(10).unwrap() as usize;
                let previous = crate::program_status::focused_identity(app);
                if let Some((_, path)) = app.display_map.iter().find(|(d, _)| *d == idx) {
                    let path = path.clone();
                    if let Some(win) = app.windows.get_mut(app.active_idx) {
                        win.active_path = path;
                    }
                    if crate::program_status::focused_identity(app) != previous {
                        crate::program_status::acknowledge_focused(app);
                    }
                }
                app.mode = Mode::Passthrough;
                return Ok(());
            }
        }
        return Ok(());
    }
    // In copy mode, interpret characters as copy-mode actions (never send to PTY)
    if matches!(app.mode, Mode::CopyMode) {
        let mut chars = text.char_indices();
        while let Some((i, c)) = chars.next() {
            handle_copy_mode_char(app, c)?;
            if matches!(app.mode, Mode::CopyMode) {
                continue;
            }
            // The key opened a copy mode prompt (`/`, `?`, `:`): what follows
            // is typed into it, exactly as if the characters had come one
            // send-text at a time. Without this, `send-keys ':500'` or a
            // paste of `/foo` fed `500` / `foo` to the copy mode keys.
            if app.mode.in_copy() {
                let rest = &text[i + c.len_utf8()..];
                if !rest.is_empty() {
                    return send_text_to_active(app, rest);
                }
            }
            // Copy mode ended (`q`, a yank, ...) or something else took over:
            // drop the rest. Running it as copy mode keys on a pane that has
            // left copy mode does nothing useful, and sending it to the shell
            // would type text nobody meant for it.
            break;
        }
        return Ok(());
    }
    // In copy-search mode, append characters to the search input
    if matches!(app.mode, Mode::CopySearch { .. }) {
        let back = app.copy_prompt_back;
        if let Mode::CopySearch { ref mut input, .. } = app.mode {
            crate::copy_mode::prompt_insert(input, back, text);
        }
        refresh_search_prompt(app);
        return Ok(());
    }
    // Same for the goto-line prompt: while it is open the copy-mode keys are
    // inactive and every character is part of the line number.
    if matches!(app.mode, Mode::CopyGoto { .. }) {
        let back = app.copy_prompt_back;
        if let Mode::CopyGoto { ref mut input } = app.mode {
            crate::copy_mode::prompt_insert(input, back, text);
        }
        refresh_goto_prompt(app);
        return Ok(());
    }
    // A prompt opened by a copy mode binding takes the characters one at a
    // time: a `-1` prompt is answered by the first, and whatever follows is a
    // copy mode key again, as it would be if it had arrived separately.
    if matches!(app.mode, Mode::CopyCommandPrompt(_)) {
        use crate::copy_prompt::{feed, Fed, PromptKey};
        for (i, c) in text.char_indices() {
            let pk = match c {
                '\r' | '\n' => PromptKey::Enter,
                '\x1b' => PromptKey::Escape,
                '\x08' | '\x7f' => PromptKey::Backspace,
                c => PromptKey::Char(c),
            };
            let fed = feed(app, pk);
            if fed == Fed::Reprocess || !matches!(app.mode, Mode::CopyCommandPrompt(_)) {
                let from = if fed == Fed::Reprocess { i } else { i + c.len_utf8() };
                let rest = &text[from..];
                if !rest.is_empty() && app.mode.in_copy() {
                    return send_text_to_active(app, rest);
                }
                return Ok(());
            }
        }
        return Ok(());
    }

    // select-pane -d (tmux PANE_INPUTOFF): every mode above has had its turn,
    // so what is left is input for the program, and an input-off pane takes
    // none of it, nor do its synchronized siblings (`input_target_accepts_input`).
    if !input_target_accepts_input(app) {
        return Ok(());
    }

    // A focused floating pane (tmux new-pane) receives input instead of the
    // tiled active pane, while the layout keeps rendering underneath.
    {
        let win = &mut app.windows[app.active_idx];
        if let Some(fi) = win.floating_focus {
            if let Some(fp) = win.floating.get_mut(fi) {
                write_pane_input(&mut fp.pane, text.as_bytes());
                return Ok(());
            }
        }
    }

    if app.sync_input {
        // Fan out to ALL panes in the current window, except an input-off one
        // (tmux window_pane_copy_key).
        let win = &mut app.windows[app.active_idx];
        fn write_all_panes(node: &mut Node, text: &[u8]) {
            match node {
                Node::Leaf(p) if !p.accepts_input() => {}
                Node::Leaf(p) => write_pane_input(p, text),
                Node::Split { children, .. } => { for c in children { write_all_panes(c, text); } }
            }
        }
        write_all_panes(&mut win.root, text.as_bytes());
    } else {
        let win = &mut app.windows[app.active_idx];
        if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
            write_pane_input(p, text.as_bytes());
        }
    }
    Ok(())
}

/// Dispatch a single character as a copy-mode action.
fn handle_copy_mode_char(app: &mut AppState, c: char) -> io::Result<()> {
    // User bindings from `bind -T copy-mode-vi` / `-T copy-mode` win over the
    // built-ins below.
    //
    // The live client/server path reaches copy mode here rather than through
    // `handle_key`, so check the table before pending state and built-ins.
    if let Some(action) = copy_mode_binding(app, (KeyCode::Char(c), KeyModifiers::NONE)) {
        if run_copy_mode_binding(app, &action) {
            return Ok(());
        }
    }
    // Handle text-object pending state (waiting for w/W after a/i)
    if let Some(prefix) = app.copy_text_object_pending.take() {
        match (prefix, c) {
            (0, 'w') => { crate::copy_mode::select_a_word(app); }
            (1, 'w') => { crate::copy_mode::select_inner_word(app); }
            (0, 'W') => { crate::copy_mode::select_a_word_big(app); }
            (1, 'W') => { crate::copy_mode::select_inner_word_big(app); }
            _ => {}
        }
        return Ok(());
    }
    // Handle find-char pending state (waiting for char after f/F/t/T).
    // Consume any numeric prefix so e.g. "3fx" jumps to the 3rd 'x' (#413).
    if let Some(pending) = app.copy_find_char_pending.take() {
        let n = app.copy_count.take().unwrap_or(1);
        for _ in 0..n {
            match pending {
                0 => crate::copy_mode::find_char_forward(app, c),
                1 => crate::copy_mode::find_char_backward(app, c),
                2 => crate::copy_mode::find_char_to_forward(app, c),
                3 => crate::copy_mode::find_char_to_backward(app, c),
                _ => {}
            }
        }
        return Ok(());
    }
    // Numeric prefix accumulation for vi-style motions (fixes #413). This path
    // handles copy-mode chars arriving via send-text (the route the client uses
    // for every plain printable key), which previously ignored counts entirely
    // so "5j" moved a single line instead of five.
    if c.is_ascii_digit() {
        let digit = c.to_digit(10).unwrap() as usize;
        if let Some(count) = app.copy_count {
            // Extend the pending count: "1" then "2" -> 12 (cap at 9999).
            app.copy_count = Some((count * 10 + digit).min(9999));
            return Ok(());
        } else if digit >= 1 {
            // Start a new count with 1-9.
            app.copy_count = Some(digit);
            return Ok(());
        }
        // digit == 0 with no existing count -> fall through to the '0'
        // line-start motion below.
    }
    // Any non-digit key consumes the pending count (default 1).
    let n = app.copy_count.take().unwrap_or(1);
    // A built-in key the user unbound does nothing, as in tmux.
    if crate::config::copy_mode_default_unbound(app, (KeyCode::Char(c), KeyModifiers::NONE)) {
        return Ok(());
    }
    match c {
        'q' | ']' => {
            exit_copy_mode(app);
        }
        '\x1b' => { crate::copy_mode::escape_key(app); }
        'h' => { for _ in 0..n { move_copy_cursor(app, -1, 0); } }
        'l' => { for _ in 0..n { move_copy_cursor(app, 1, 0); } }
        'k' => { for _ in 0..n { move_copy_cursor(app, 0, -1); } }
        'j' => { for _ in 0..n { move_copy_cursor(app, 0, 1); } }
        // vi spellings only: emacs reaches history-top/bottom through M-< /
        // M-> (a key, not a character) or a user binding, exactly as tmux
        // does.  See the g/G note in handle_key.
        'g' if app.mode_keys != "emacs" => { scroll_to_top(app); }
        'G' if app.mode_keys != "emacs" => { scroll_to_bottom(app); }
        // tmux binds this prompt to `:` in copy-mode-vi (key-bindings.c:608).
        // The emacs table spells it `g` (key-bindings.c:530), where history-top
        // is `M-<`; psmux leaves `g` unbound there, which is left alone here.
        ':' if app.mode_keys != "emacs" => { open_goto_prompt(app); }
        'w' => { for _ in 0..n { crate::copy_mode::move_word_forward(app); } }
        'b' => { for _ in 0..n { crate::copy_mode::move_word_backward(app); } }
        'e' => { for _ in 0..n { crate::copy_mode::move_word_end(app); } }
        'W' => { for _ in 0..n { crate::copy_mode::move_word_forward_big(app); } }
        'B' => { for _ in 0..n { crate::copy_mode::move_word_backward_big(app); } }
        'E' => { for _ in 0..n { crate::copy_mode::move_word_end_big(app); } }
        // Shift+J / Shift+K scroll one line and leave the cursor alone. tmux binds
        // them only in copy-mode-vi (key-bindings.c:680 and :681), so they are vi
        // only here too. This is the path a real printable keypress takes on
        // Windows, so without an arm here the keys were dead (#596).
        'J' if app.mode_keys != "emacs" => { for _ in 0..n { scroll_copy_down(app, 1); } }
        'K' if app.mode_keys != "emacs" => { for _ in 0..n { scroll_copy_up(app, 1); } }
        'H' => { crate::copy_mode::move_to_screen_top(app); }
        'M' => { crate::copy_mode::move_to_screen_middle(app); }
        'L' => { crate::copy_mode::move_to_screen_bottom(app); }
        // Paragraph jumps and bracket matching (#498). These reached the
        // KeyCode table but not this one, and this is the path the client
        // actually uses for plain printable keys, so they were dead keys.
        '{' => { for _ in 0..n { crate::copy_mode::move_prev_paragraph(app); } }
        '}' => { for _ in 0..n { crate::copy_mode::move_next_paragraph(app); } }
        '%' => { crate::copy_mode::move_matching_bracket(app); }
        'z' => { crate::copy_mode::scroll_middle(app); }
        // Mark, jump repeat (#498) and the one shot refresh-from-pane (#694)
        'X' => { crate::copy_mode::set_mark(app); }
        ';' => { for _ in 0..n { crate::copy_mode::jump_again(app); } }
        ',' => { for _ in 0..n { crate::copy_mode::jump_reverse(app); } }
        'r' => { crate::copy_mode::refresh_from_pane(app); }
        // tmux binds P to toggle-position in BOTH default copy-mode tables
        // (`key-bindings.c`), so it is not gated on mode-keys here either.
        'P' => { crate::copy_mode::toggle_position(app); }
        // Preserve the count so e.g. "3fx" finds the 3rd 'x' (consumed above).
        'f' => { app.copy_find_char_pending = Some(0); app.copy_count = Some(n); }
        'F' => { app.copy_find_char_pending = Some(1); app.copy_count = Some(n); }
        't' => { app.copy_find_char_pending = Some(2); app.copy_count = Some(n); }
        'T' => { app.copy_find_char_pending = Some(3); app.copy_count = Some(n); }
        'D' => { crate::copy_mode::copy_end_of_line(app)?; exit_copy_mode(app); }
        '0' => { crate::copy_mode::move_to_line_start(app); }
        '$' => { crate::copy_mode::move_to_line_end(app); }
        '^' => { crate::copy_mode::move_to_first_nonblank(app); }
        ' ' => { crate::copy_mode::begin_selection(app); }
        // tmux binds v to rectangle-toggle in copy-mode-vi (key-bindings.c:705)
        // and Space to begin-selection (:656); the legacy dispatcher and the
        // docs already said so, but this path, the one the client uses, began
        // a selection (discussion #694). The emacs table has no v in tmux, and
        // psmux keeps its old begin-selection there.
        'v' if app.mode_keys == "vi" => { crate::copy_mode::toggle_rectangle(app); }
        'v' => { crate::copy_mode::begin_selection(app); }
        'V' => { crate::copy_mode::select_line(app); }
        'o' => {
            if let (Some(a), Some(p)) = (app.copy_anchor, app.copy_pos) {
                app.copy_anchor = Some(p);
                app.copy_anchor_scroll_offset = app.copy_scroll_offset;
                app.copy_pos = Some(a);
            }
        }
        'A' => {
            if let (Some(_), Some(_)) = (app.copy_anchor, app.copy_pos) {
                let prev = app.paste_buffers.first().map(|b| b.name.clone());
                yank_selection(app)?;
                app.paste_append_new_top_to(prev);
                exit_copy_mode(app);
            }
        }
        'y' => { yank_selection(app)?; exit_copy_mode(app); }
        '/' => { open_search_prompt(app, true); }
        '?' => { open_search_prompt(app, false); }
        'n' => { search_next(app); }
        'N' => { search_prev(app); }
        'i' => { app.copy_text_object_pending = Some(1); }  // inner text object
        'a' => { app.copy_text_object_pending = Some(0); }  // a text object
        _ => {} // Swallow unrecognized characters in copy mode
    }
    Ok(())
}

/// Whether a `send-key` name is Escape with the Meta modifier (`M-Escape`,
/// `M-esc`, any case, Ctrl and Shift allowed alongside).  tmux has no legacy
/// encoding for Ctrl or Shift on Escape, so with Meta present the key is
/// `\033\033` whatever else is held (input-keys.c), and without Meta it is a
/// plain Escape.
pub(crate) fn is_meta_escape_name(name: &str) -> bool {
    let mut rest = name;
    let mut meta = false;
    loop {
        let lower = rest.get(..2).map(|s| s.to_ascii_lowercase());
        match lower.as_deref() {
            Some("m-") => { meta = true; rest = &rest[2..]; }
            Some("c-") | Some("s-") => { rest = &rest[2..]; }
            _ => break,
        }
    }
    meta && (rest.eq_ignore_ascii_case("escape") || rest.eq_ignore_ascii_case("esc"))
}

pub fn send_key_to_active(app: &mut AppState, k: &str) -> io::Result<()> {
    // A user key (UserN, crate::user_keys) never reaches the pane or a mode:
    // tmux ignores it on the way to the pane (input-keys.c:676).
    if crate::user_keys::parse(k).is_some() {
        return Ok(());
    }
    // In clock mode, any key exits back to passthrough
    if matches!(app.mode, Mode::ClockMode) {
        app.mode = Mode::Passthrough;
        return Ok(());
    }
    // Route named keys to active overlay (so CLI send-keys can interact with overlays)
    if matches!(app.mode, Mode::PopupMode { .. }) {
        // Map named keys to VT sequences for the popup PTY
        let seq = match k {
            "enter" => Some("\r"),
            "esc" | "escape" => {
                app.mode = Mode::Passthrough;
                return Ok(());
            }
            "tab" => Some("\t"),
            "backspace" | "bspace" => Some("\x7f"),
            "up" => Some("\x1b[A"),
            "down" => Some("\x1b[B"),
            "right" => Some("\x1b[C"),
            "left" => Some("\x1b[D"),
            "home" => Some("\x1b[H"),
            "end" => Some("\x1b[F"),
            "pageup" | "ppage" => Some("\x1b[5~"),
            "pagedown" | "npage" => Some("\x1b[6~"),
            "delete" | "dc" => Some("\x1b[3~"),
            "space" => Some(" "),
            _ => None,
        };
        if let Some(seq) = seq {
            if let Mode::PopupMode { ref mut popup_pane, .. } = app.mode {
                if let Some(ref mut pty) = popup_pane {
                    let _ = pty.writer.write_all(seq.as_bytes());
                    let _ = pty.writer.flush();
                }
            }
        }
        return Ok(());
    }
    if let Mode::ConfirmMode { ref command, default_yes, .. } = app.mode {
        match k {
            "esc" | "escape" => {
                app.mode = Mode::Passthrough;
            }
            // Enter answers yes only with -y (cmd-confirm-before.c:134).
            "enter" => {
                let cmd = command.clone();
                app.mode = Mode::Passthrough;
                if default_yes {
                    let _ = execute_command_string(app, &cmd);
                }
            }
            _ => {} // y/n handled via send_text_to_active
        }
        return Ok(());
    }
    if matches!(app.mode, Mode::MenuMode { .. }) {
        match k {
            "up" => {
                if let Mode::MenuMode { ref mut menu } = app.mode {
                    if menu.selected > 0 { menu.selected -= 1; }
                }
            }
            "down" => {
                if let Mode::MenuMode { ref mut menu } = app.mode {
                    let len = menu.items.len();
                    if menu.selected + 1 < len { menu.selected += 1; }
                }
            }
            "enter" => {
                if let Mode::MenuMode { ref menu } = app.mode {
                    if let Some(item) = menu.items.get(menu.selected) {
                        if !item.is_separator && !item.command.is_empty() {
                            let cmd = item.command.clone();
                            app.mode = Mode::Passthrough;
                            // As MenuSelect runs it: the config parser has
                            // no arm for kill-pane or split-window.
                            let _ = execute_command_string(app, &cmd);
                            return Ok(());
                        }
                    }
                }
                app.mode = Mode::Passthrough;
            }
            "esc" | "escape" | "q" => {
                app.mode = Mode::Passthrough;
            }
            _ => {}
        }
        return Ok(());
    }
    if matches!(app.mode, Mode::PaneChooser { .. }) {
        match k {
            "esc" | "escape" => {
                app.mode = Mode::Passthrough;
            }
            _ => {}
        }
        return Ok(());
    }
    // --- Copy-search mode: handle esc/enter/backspace ---
    if matches!(app.mode, Mode::CopySearch { .. }) {
        match k {
            // tmux's prompt closes on Escape, C-c and C-g (prompt.c).
            "esc" | "escape" | "C-c" | "c-c" | "C-g" | "c-g" => { close_copy_prompt(app); }
            "enter" => {
                if let Mode::CopySearch { ref input, forward } = app.mode {
                    let query = input.clone();
                    let fwd = forward;
                    crate::copy_mode::remember_search(app, &query);
                    app.copy_search_query = query.clone();
                    app.copy_search_forward = fwd;
                    // search_copy_mode parks the cursor on the first match and
                    // scrolls the viewport to it when it is in history (#612).
                    search_copy_mode(app, &query, fwd);
                }
                close_copy_prompt(app);
            }
            _ => {
                let mut back = app.copy_prompt_back;
                let mut recall = None;
                if let Mode::CopySearch { ref mut input, .. } = app.mode {
                    let buffers = &app.paste_buffers;
                    match crate::copy_mode::prompt_edit(input, &mut back, &mut app.prompt_saved, &app.word_separators, k,
                        || buffers.first().map(|b| b.data.clone())) {
                        crate::copy_mode::PromptEdit::HistoryUp => recall = Some(true),
                        crate::copy_mode::PromptEdit::HistoryDown => recall = Some(false),
                        _ => {}
                    }
                }
                app.copy_prompt_back = back;
                if let Some(up) = recall {
                    let mut pos = app.copy_search_history_pos;
                    if let Some(text) = crate::copy_mode::search_history_step(&app.copy_search_history, &mut pos, up) {
                        if let Mode::CopySearch { ref mut input, .. } = app.mode { *input = text; }
                        app.copy_prompt_back = 0;
                    }
                    app.copy_search_history_pos = pos;
                }
                // Every key redraws the prompt: the SendKey handler clears the
                // status line before it gets here, so a key the prompt did not
                // use (an arrow, before this) left it open but invisible.
                refresh_search_prompt(app);
            }
        }
        return Ok(());
    }

    // --- A prompt opened by a copy mode binding ---
    if matches!(app.mode, Mode::CopyCommandPrompt(_)) {
        use crate::copy_prompt::{feed, Fed, PromptKey};
        let pk = match k {
            "enter" => PromptKey::Enter,
            "esc" | "escape" => PromptKey::Escape,
            "backspace" | "bspace" => PromptKey::Backspace,
            "space" => PromptKey::Char(' '),
            other => PromptKey::Named(other),
        };
        if feed(app, pk) == Fed::Reprocess && app.mode.in_copy() {
            return send_key_to_active(app, k);
        }
        return Ok(());
    }

    // --- Copy goto-line prompt: handle esc/enter/backspace ---
    if matches!(app.mode, Mode::CopyGoto { .. }) {
        match k {
            "esc" | "escape" => { close_copy_prompt(app); }
            "enter" => {
                let typed = match app.mode {
                    Mode::CopyGoto { ref input } => input.clone(),
                    _ => String::new(),
                };
                close_copy_prompt(app);
                crate::copy_mode::run_goto_line(app, &typed);
            }
            "C-c" | "c-c" | "C-g" | "c-g" => { close_copy_prompt(app); }
            _ => {
                let mut back = app.copy_prompt_back;
                if let Mode::CopyGoto { ref mut input } = app.mode {
                    let buffers = &app.paste_buffers;
                    crate::copy_mode::prompt_edit(input, &mut back, &mut app.prompt_saved, &app.word_separators, k,
                        || buffers.first().map(|b| b.data.clone()));
                }
                app.copy_prompt_back = back;
                refresh_goto_prompt(app);
            }
        }
        return Ok(());
    }

    // --- Copy mode: full vi-style key table ---
    if matches!(app.mode, Mode::CopyMode) {
        // User `bind -T copy-mode-vi` / `-T copy-mode` bindings win over the
        // built-in defaults below. See handle_copy_mode_char for why this was
        // missing. `k` is a canonical key NAME here ("escape", "C-v", ...), so
        // it goes back through the same parser the config used to produce the
        // table's keys — that keeps one definition of what a key name means.
        if let Some((code, mods)) = crate::config::parse_key_string(k) {
            if let Some(action) = copy_mode_binding(app, (code, mods)) {
                if run_copy_mode_binding(app, &action) {
                    return Ok(());
                }
            }
        }
        // A numeric prefix typed before one of these keys repeats the motion,
        // and ANY key consumes the pending count so it cannot leak into the
        // next one.  tmux runs the whole motion `wme->prefix` times
        // (window-copy.c:2254 for page-up, :1791 for halfpage-up), and
        // `handle_key` has done this since #413 while this route never did:
        // `3` then `C-b` paged once and then moved the NEXT motion three lines.
        let copy_repeat = app.copy_count.take().unwrap_or(1);
        // A built-in key the user unbound does nothing, as in tmux.
        if let Some(key) = crate::config::parse_key_string(k) {
            if crate::config::copy_mode_default_unbound(app, key) {
                return Ok(());
            }
        }
        match k {
            "q" => {
                exit_copy_mode(app);
            }
            // vi: clear-selection, emacs: cancel (key-bindings.c:654, :577).
            "esc" | "escape" => { crate::copy_mode::escape_key(app); }
            "enter" => {
                // Copy selection and exit copy mode (vi Enter)
                if app.copy_anchor.is_some() {
                    yank_selection(app)?;
                }
                exit_copy_mode(app);
            }
            "space" => { crate::copy_mode::begin_selection(app); }
            "up" => { for _ in 0..copy_repeat { move_copy_cursor(app, 0, -1); } }
            "down" => { for _ in 0..copy_repeat { move_copy_cursor(app, 0, 1); } }
            "pageup" => { for _ in 0..copy_repeat { crate::copy_mode::page_scroll(app, true, false); } }
            "pagedown" => { for _ in 0..copy_repeat { crate::copy_mode::page_scroll(app, false, false); } }
            "left" => { for _ in 0..copy_repeat { move_copy_cursor(app, -1, 0); } }
            "right" => { for _ in 0..copy_repeat { move_copy_cursor(app, 1, 0); } }
            "home" => { crate::copy_mode::move_to_line_start(app); }
            "end" => { crate::copy_mode::move_to_line_end(app); }
            "C-b" | "c-b" => {
                for _ in 0..copy_repeat {
                    if app.mode_keys == "emacs" { move_copy_cursor(app, -1, 0); }
                    else { crate::copy_mode::page_scroll(app, true, false); }
                }
            }
            "C-f" | "c-f" => {
                for _ in 0..copy_repeat {
                    if app.mode_keys == "emacs" { move_copy_cursor(app, 1, 0); }
                    else { crate::copy_mode::page_scroll(app, false, false); }
                }
            }
            // tmux copy-mode C-p/C-n are cursor motions (key-bindings.c:571/:572),
            // and copy-mode-vi does not bind them at all. psmux keeps them active in
            // both mode-keys tables, but as CURSOR motion, matching tmux (#596).
            "C-n" | "c-n" => { for _ in 0..copy_repeat { move_copy_cursor(app, 0, 1); } }
            "C-p" | "c-p" => { for _ in 0..copy_repeat { move_copy_cursor(app, 0, -1); } }
            // Ctrl+Up / Ctrl+Down scroll the viewport one line without moving the
            // cursor. tmux binds these in BOTH copy-mode (key-bindings.c:635/:636)
            // and copy-mode-vi (:727/:728); psmux had no arm at all, so a real
            // Ctrl+Arrow in copy mode was silently swallowed (#596).
            "C-Up" | "c-up" | "C-up" => { for _ in 0..copy_repeat { scroll_copy_up(app, 1); } }
            "C-Down" | "c-down" | "C-down" => { for _ in 0..copy_repeat { scroll_copy_down(app, 1); } }
            "C-a" | "c-a" => { crate::copy_mode::move_to_line_start(app); }
            // The one place the two tmux copy tables really disagree: copy-mode
            // binds C-e to end-of-line and leaves C-y unbound, copy-mode-vi binds
            // C-e to scroll-down and C-y to scroll-up (key-bindings.c:645 and
            // :653). vi mode follows the vi table, and `$` is the vi way to reach
            // the end of a line (#596).
            "C-e" | "c-e" => {
                if app.mode_keys == "emacs" { crate::copy_mode::move_to_line_end(app); }
                else { for _ in 0..copy_repeat { scroll_copy_down(app, 1); } }
            }
            "C-y" | "c-y" => {
                if app.mode_keys != "emacs" { for _ in 0..copy_repeat { scroll_copy_up(app, 1); } }
            }
            // The copy-mode-vi table binds C-v to rectangle-toggle
            // (key-bindings.c:652 in 3.7c); only the emacs copy-mode table
            // pages down with it (:575).  This route had no mode-keys branch
            // at all, so a vi user's C-v paged down and block selection was
            // unreachable from the keyboard.
            // rectangle-toggle takes no count in tmux
            // (window_copy_cmd_rectangle_toggle has no `np` loop), so only the
            // emacs page motion repeats here.
            "C-v" | "c-v" => {
                if app.mode_keys == "emacs" {
                    for _ in 0..copy_repeat { crate::copy_mode::page_scroll(app, false, false); }
                } else { crate::copy_mode::toggle_rectangle(app); }
            }
            "M-v" | "m-v" => { for _ in 0..copy_repeat { crate::copy_mode::page_scroll(app, true, false); } }
            // history-top / history-bottom, the emacs spelling of vi's g/G
            // (key-bindings.c:619 and :620).  Like M-x below, these reach
            // copy mode as NAMED keys, so the `KeyCode::Char('<') + ALT` arm
            // in handle_key never runs for them: without an arm here
            // `send-key M-<` was silently swallowed, which is what a real
            // Alt+< in an attached client sends.
            "M-<" | "m-<" => { scroll_to_top(app); }
            "M->" | "m->" => { scroll_to_bottom(app); }
            "M-f" | "m-f" => { for _ in 0..copy_repeat { crate::copy_mode::move_word_forward(app); } }
            "M-b" | "m-b" => { for _ in 0..copy_repeat { crate::copy_mode::move_word_backward(app); } }
            "M-w" | "m-w" => { yank_selection(app)?; exit_copy_mode(app); }
            // jump-to-mark (#498). Alt keys reach copy mode as named keys via
            // `send-key M-x`, not through the char table, so this is the arm
            // that actually runs when the user presses M-x.
            "M-x" | "m-x" => { crate::copy_mode::jump_to_mark(app); }
            "C-s" | "c-s" => { open_search_prompt(app, true); }
            "C-r" | "c-r" => { open_search_prompt(app, false); }
            "C-c" | "c-c" => {
                exit_copy_mode(app);
            }
            "C-g" | "c-g" => {
                exit_copy_mode(app);
            }
            "c-space" | "C-space" => {
                // Set mark (anchor) at current position
                if let Some((r, c)) = crate::copy_mode::get_copy_pos(app) {
                    app.copy_anchor = Some((r, c));
                    app.copy_anchor_scroll_offset = app.copy_scroll_offset;
                    app.copy_pos = Some((r, c));
                }
            }
            "C-u" | "c-u" => { for _ in 0..copy_repeat { crate::copy_mode::page_scroll(app, true, true); } }
            "C-d" | "c-d" => { for _ in 0..copy_repeat { crate::copy_mode::page_scroll(app, false, true); } }
            _ => {}
        }
        return Ok(());
    }
    
    // Write a named key to a single pane (extracted for sync_input support).
    fn write_named_key_to_pane(p: &mut crate::types::Pane, k: &str, xterm: bool) {
        if let Some(mods) = enter_key_modifiers(k) {
            write_enter_to_pane(p, mods, xterm);
            return;
        }
        // Issue #860: a pane in an extended key mode takes tmux's extended
        // form of the key (input-keys.c input_key), ahead of every legacy arm.
        if let Some(bytes) = pane_extended_named_key_bytes(p, xterm, k) {
            write_pane_input(p, &bytes);
            crate::debug_log::input_log("extended-key",
                &format!("#860 {} as {:?} pid={:?}", k, String::from_utf8_lossy(&bytes), p.child_pid));
            return;
        }
        // Issue #1095: a key whose legacy byte this pane's host would turn into
        // another key goes to a record reader as its own record.
        #[cfg(windows)]
        if let Some(rec) = legacy_host_key_record(k) {
            if write_key_record_to_console(p, rec) {
                return;
            }
        }
        use std::io::Write as _;
        match k {
            "tab" => write_key_seq(p, b"\t"),
            "btab" | "backtab" => write_key_seq(p, b"\x1b[Z"),
            "backspace" => write_key_seq(p, b"\x7f"),
            "delete" => write_key_seq(p, b"\x1b[3~"),
            "esc" => write_key_seq(p, b"\x1b"),
            // Alt+Escape, which is what a front end's `ESC ESC` becomes on
            // the console input route (#766).  tmux writes M-Escape as the
            // meta prefix plus Escape, `\033\033` (input-keys.c).
            s if is_meta_escape_name(s) => write_key_seq(p, b"\x1b\x1b"),
            "up" => write_key_seq(p, b"\x1b[A"),
            "down" => write_key_seq(p, b"\x1b[B"),
            "right" => write_key_seq(p, b"\x1b[C"),
            "left" => write_key_seq(p, b"\x1b[D"),
            "home" => write_key_seq(p, b"\x1b[H"),
            "end" => write_key_seq(p, b"\x1b[F"),
            "pageup" => write_key_seq(p, b"\x1b[5~"),
            "pagedown" => write_key_seq(p, b"\x1b[6~"),
            "insert" => write_key_seq(p, b"\x1b[2~"),
            "space" => write_key_seq(p, b" "),
            s if s.starts_with("f") && s.len() >= 2 && s.len() <= 3 => {
                if let Ok(n) = s[1..].parse::<u8>() {
                    let seq = function_key_seq(n);
                    if !seq.is_empty() { write_key_seq(p, seq.as_bytes()); }
                }
            }
            // Ctrl+Shift+<letter>: inject a native KEY_EVENT carrying BOTH the
            // Ctrl and Shift modifier flags so console-input apps (ReadConsoleInputW)
            // can distinguish it from a plain Ctrl+<letter> (issue #368: psmux used
            // to collapse Ctrl+Shift+V to Ctrl+V, stripping Shift).  We deliberately
            // do NOT also write the raw C0 byte: emitting both double-delivers the
            // key (issue #363).  VT-pipe apps still receive ConPTY's translation of
            // this single event.
            s if (s.starts_with("C-S-") || s.starts_with("c-s-"))
                && s.chars().count() == 5
                && s.chars().nth(4).map_or(false, |c| c.is_ascii_alphabetic()) =>
            {
                let c = s.chars().nth(4).unwrap().to_ascii_lowercase();
                let ctrl_char = (c as u8) & 0x1F;
                #[cfg(windows)]
                {
                    let injected = if let Some(pid) = p.child_pid {
                        crate::platform::mouse_inject::send_modified_key_event(pid, c, true, false, true)
                    } else {
                        false
                    };
                    if !injected {
                        // No child pid / injection failed: fall back to the raw
                        // control byte (Shift unrepresentable, but key still arrives).
                        let _ = p.writer.write_all(&[ctrl_char]);
                    }
                }
                #[cfg(not(windows))]
                {
                    // Non-Windows: no console-input modifier channel; legacy VT has
                    // no distinct Ctrl+Shift+<letter> encoding, so deliver the byte.
                    let _ = p.writer.write_all(&[ctrl_char]);
                }
            }
            // Ctrl+Shift+<punctuation/digit> that collapses to a single C0 byte.
            // ConPTY terminals (Alacritty, WezTerm) deliver Ctrl+/ as VK_OEM_MINUS
            // with Ctrl+Shift, so the client forwards it as "C-S--".  That must
            // reach the child as 0x1f (^_) — identical to Ctrl+_ and to tmux — so
            // neovim's Ctrl+/ comment-toggle fires.  Before this branch, "C-S--"
            // matched neither the alphabetic C-S- arm nor the len==3 C- arm and
            // was silently dropped (issue #394).  No native KEY_EVENT injection:
            // the raw byte is enough (ConPTY reconstructs the key) and injecting
            // both would double-deliver (issue #363).
            s if (s.starts_with("C-S-") || s.starts_with("c-s-"))
                && s.chars().count() == 5
                && s.chars().nth(4).map_or(false, |c| !c.is_ascii_alphabetic()) =>
            {
                let c = s.chars().nth(4).unwrap();
                // Issue #623: same record reader exception as the C- arm below.
                // Far binds Ctrl+Shift+<digit> to its folder shortcuts, and the
                // byte this arm writes for C-S-1 is the character '1'.
                #[cfg(windows)]
                if write_ctrl_key_as_record(p, c, true) {
                    return;
                }
                if let Some(byte) = ctrl_char_send_keys_byte(c) {
                    write_pane_input(p, &[byte]);
                }
            }
            // Ctrl+Break (issue #454).  The attached client traps the Ctrl+Break
            // console signal — which Windows never delivers as a keystroke — and
            // forwards it here as `send-key C-Break` so it interrupts the running
            // program instead of tearing down the client / session.
            //
            // We deliver a GENUINE CTRL_BREAK_EVENT to the pane's ConPTY child,
            // exactly like Windows Terminal.  Ctrl+Break exists to stop a program
            // that *ignores* Ctrl+C, so the old Ctrl+C path (raw 0x03 + a
            // CTRL_C_EVENT) was not enough — a Ctrl+C-immune program survived it.
            // Attaching to the child's console places us in its process group and
            // the broadcast reaches the child (proven to kill a Ctrl+C-immune
            // program); the server survives via its own CTRL_BREAK-surviving
            // console handler.  See platform::mouse_inject::send_ctrl_break_event.
            "break" | "Break" | "C-Break" | "c-break" | "C-break" => {
                #[cfg(windows)]
                if let Some(pid) = p.child_pid {
                    crate::platform::mouse_inject::send_ctrl_break_event(pid, false);
                }
            }
            // Ctrl+Space, which reaches the server under this name for a
            // physical Ctrl+Space, Ctrl+2 and Ctrl+Shift+2 alike: Windows
            // encodes all three as the same NUL key record and
            // `fold_nul_to_ctrl_space` folds them together, exactly as tmux
            // does in tty-keys.c ("C-Space is special").  The byte is NUL,
            // which is tmux's `standard_map` entry for both ' ' and '2'.
            "C-Space" | "c-space" | "C-space" => {
                #[cfg(windows)]
                if write_ctrl_key_as_record(p, ' ', false) {
                    return;
                }
                write_key_seq(p, b"\x00");
            }
            s if s.starts_with("C-") && s.len() == 3 => {
                let c = s.chars().nth(2).unwrap_or('c');
                // Issue #623: a record reading pane gets the modifier that the
                // legacy byte cannot carry.  Every other pane falls through to
                // the tmux byte below.
                #[cfg(windows)]
                if write_ctrl_key_as_record(p, c, false) {
                    return;
                }
                // A typed Ctrl+<letter> takes the record `send-keys C-<letter>`
                // writes (#305), on a host that parses win32 input mode: its
                // control byte alone reached a record reader as another key for
                // C-h, C-i, C-j and C-m (see ctrl_letter_win32_seq).  C-c keeps
                // the byte and the interrupt router below.
                #[cfg(windows)]
                if pane_host_parses_win32_input(p) {
                    if let Some(seq) = ctrl_letter_win32_seq(c) {
                        let _ = p.writer.write_all(seq.as_bytes());
                        let _ = p.writer.flush();
                        // The record latches this ConPTY (#588).
                        p.win32_input_latched = true;
                        crate::debug_log::input_log(
                            "ctrl-record",
                            &format!("Ctrl+{} as win32 record, pid={:?}", c, p.child_pid),
                        );
                        return;
                    }
                }
                // tmux-parity mapping so C-/ -> 0x1f (^_), not the naive '/' & 0x1f
                // == 0x0f (^O) collision with C-o (issue #226/#394).  Letters keep
                // their usual byte (a->0x01 …), so Ctrl+<letter> is unaffected.
                let ctrl_char = ctrl_char_send_keys_byte(c)
                    .unwrap_or((c.to_ascii_lowercase() as u8) & 0x1F);
                // Keep control bytes raw so ConPTY can generate console
                // control events (e.g. CTRL_C_EVENT for \x03). Escape aliases
                // (C-[ and C-3) must use write_pane_input's #588 repair once
                // the pane's ConPTY has latched into win32 input mode (#879).
                //
                // ConPTY already reconstructs the proper VK + LEFT_CTRL_PRESSED
                // console key event from this raw C0 byte, so console apps
                // (PSReadLine, neovim) receive a correct Ctrl+<letter> event
                // from the byte alone.  We must therefore NOT also inject a
                // separate KEY_EVENT via WriteConsoleInputW for letters — doing
                // both delivered the key TWICE (issue #363: a single <C-w>
                // arrived as <C-w><C-w>, turning neovim's window command into a
                // no-op and making `<C-w>s` behave like a bare `s`; PSReadLine's
                // Ctrl+W likewise deleted two words instead of one).
                // Ctrl+C is the sole exception: the interrupt router runs so the
                // child's console handler can be signalled (SIGINT parity, #338)
                // — BEFORE the byte, because when the router decides "raw 0x03
                // only" it may strip PROCESSED_INPUT from the pane console so
                // conhost delivers the byte as input instead of converting it
                // into a console-wide CTRL_C_EVENT that aborts a booting WSL
                // launch (#579). Writing first loses that race.
                #[cfg(windows)]
                let press = if c.eq_ignore_ascii_case(&'c') {
                    p.child_pid.map(|pid| crate::platform::mouse_inject::send_ctrl_c_event(pid, false))
                } else { None };
                // Through write_pane_input, never straight to the writer: C-[
                // is 0x1b, a lone ESC, and on a ConPTY that a win32 record
                // has latched (any arrow or function key into nvim does) a
                // bare 0x1b is held by conhost and fuses with the next key,
                // so C-[ vanished and took the Backspace after it along
                // (issue #860, the #588 repair this arm used to skip).
                write_pane_input(p, &[ctrl_char]);
                // Issue #1156: 0x03 is a plain writer write here (no record,
                // no console lock), so the press can wait for its signal.
                #[cfg(windows)]
                if let Some(press) = press { press.byte_written(); }
            }
            s if (s.starts_with("M-") || s.starts_with("m-")) && s.len() == 3 => {
                let c = s.chars().nth(2).unwrap_or('a');
                // Try native console injection (WriteConsoleInputW with LEFT_ALT_PRESSED)
                // first.  ConPTY does NOT reassemble ESC+char into Alt+key events, so
                // PSReadLine Alt+f/Alt+b/etc. won't work via the VT path.
                let injected = if let Some(pid) = p.child_pid {
                    crate::platform::mouse_inject::send_alt_key_event(pid, c)
                } else {
                    false
                };
                if !injected {
                    // Fallback: VT encoding (ESC + char) — works for VT-native apps
                    let _ = write!(p.writer, "\x1b{}", c);
                }
            }
            s if (s.starts_with("C-M-") || s.starts_with("c-m-")) && s.len() == 5 => {
                let c = s.chars().nth(4).unwrap_or('c');
                // A pane that reads VT bytes gets tmux's bytes, the meta
                // prefix and the standard_map byte (input-keys.c
                // input_key_vt10x).  The injected Ctrl+Alt record below
                // reached such a pane as the control byte ALONE: a real
                // Ctrl+Alt+A through an attached client arrived as 01, not
                // 1B 01, so nvim saw <C-a> instead of <C-M-a>.
                #[cfg(windows)]
                if crate::window_ops::pane_reads_vt_bytes(p) {
                    if let Some(b) = ctrl_char_send_keys_byte(c) {
                        write_pane_input(p, &[0x1b, b]);
                    }
                    return;
                }
                // Try native console injection (WriteConsoleInputW with
                // LEFT_CTRL_PRESSED | LEFT_ALT_PRESSED).  ConPTY does NOT
                // reassemble ESC + ctrl-char into Ctrl+Alt+key.
                let injected = if let Some(pid) = p.child_pid {
                    crate::platform::mouse_inject::send_modified_key_event(pid, c, true, true, false)
                } else {
                    false
                };
                if !injected {
                    let ctrl_char = (c.to_ascii_lowercase() as u8) & 0x1F;
                    let _ = p.writer.write_all(&[0x1b, ctrl_char]);
                }
            }
            // Modifier + special key combos: C-Left, S-Right, C-S-Up, C-M-Home, etc.
            s if parse_modified_special_key(s).is_some() => {
                let seq = parse_modified_special_key(s).unwrap();
                write_key_seq(p, seq.as_bytes());
            }
            _ => {}
        }
        let _ = p.writer.flush();
    }

    // select-pane -d (tmux PANE_INPUTOFF): past the mode routing, so this key
    // is for the program.  Checked before `write_named_key_to_pane`, whose
    // Ctrl+C / Ctrl+Break signals and WriteConsoleInputW injections bypass
    // the pane writer.
    if !input_target_accepts_input(app) {
        return Ok(());
    }
    let xterm = crate::server::options::extended_keys_format_is_xterm(app);

    // A focused floating pane (tmux new-pane) receives the key instead of the
    // tiled active pane.
    {
        let win = &mut app.windows[app.active_idx];
        if let Some(fi) = win.floating_focus {
            if let Some(fp) = win.floating.get_mut(fi) {
                write_named_key_to_pane(&mut fp.pane, k, xterm);
                return Ok(());
            }
        }
    }

    // Distribute the key to all panes (sync) or just the active pane.
    if app.sync_input {
        let win = &mut app.windows[app.active_idx];
        fn send_key_all_panes(node: &mut crate::types::Node, k: &str, xterm: bool) {
            match node {
                crate::types::Node::Leaf(p) if !p.accepts_input() => {}
                crate::types::Node::Leaf(p) => write_named_key_to_pane(p, k, xterm),
                crate::types::Node::Split { children, .. } => {
                    for c in children { send_key_all_panes(c, k, xterm); }
                }
            }
        }
        send_key_all_panes(&mut win.root, k, xterm);
    } else {
        let win = &mut app.windows[app.active_idx];
        if let Some(p) = active_pane_mut(&mut win.root, &win.active_path) {
            write_named_key_to_pane(p, k, xterm);
        }
    }
    Ok(())
}

#[cfg(all(test, windows))]
#[path = "../tests-rs/support/pane_input.rs"]
pub(crate) mod pane_input_fixture;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_enter_delivery.rs"]
mod tests_enter_delivery;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_win10_child_win32_input.rs"]
mod tests_win10_child_win32_input;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_win10_extended_keys.rs"]
mod tests_win10_extended_keys;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_typed_ctrl_letter_record.rs"]
mod tests_typed_ctrl_letter_record;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_ctrl_shift_6_record_char.rs"]
mod tests_ctrl_shift_6_record_char;

#[cfg(test)]
#[path = "../tests-rs/test_input.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests-rs/test_issue226_ctrl_slash.rs"]
mod tests_issue226_ctrl_slash;

#[cfg(test)]
#[path = "../tests-rs/test_issue766_meta_escape.rs"]
mod tests_issue766_meta_escape;

#[cfg(test)]
#[path = "../tests-rs/test_issue394_ctrl_slash_conpty.rs"]
mod tests_issue394_ctrl_slash_conpty;

#[cfg(test)]
#[path = "../tests-rs/test_issue284_pageup_wsl.rs"]
mod tests_issue284_pageup_wsl;

#[cfg(test)]
#[path = "../tests-rs/test_pane_last_text_input.rs"]
mod tests_pane_last_text_input;

#[cfg(test)]
#[path = "../tests-rs/test_pane_last_special_key.rs"]
mod tests_pane_last_special_key;

#[cfg(test)]
#[path = "../tests-rs/test_issue413_copy_count.rs"]
mod tests_issue413_copy_count;

#[cfg(test)]
#[path = "../tests-rs/test_copy_mode_key_tables.rs"]
mod tests_copy_mode_key_tables;

#[cfg(test)]
#[path = "../tests-rs/test_issue596_copy_scroll_keys.rs"]
mod tests_issue596_copy_scroll_keys;

#[cfg(test)]
#[path = "../tests-rs/test_issue681_copy_page_scroll.rs"]
mod tests_issue681_copy_page_scroll;

#[cfg(test)]
#[path = "../tests-rs/test_issue681_copy_key_table.rs"]
mod tests_issue681_copy_key_table;

#[cfg(test)]
#[path = "../tests-rs/test_issue610_ctrl_backspace.rs"]
mod tests_issue610_ctrl_backspace;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_win10_record_reader_keys.rs"]
mod tests_win10_record_reader_keys;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_issue588_win32_input_escape.rs"]
mod tests_issue588_win32_input_escape;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_issue879_ctrl_bracket_escape.rs"]
mod tests_issue879_ctrl_bracket_escape;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_issue729_named_key_records.rs"]
mod tests_issue729_named_key_records;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_issue845_win32_record_gate.rs"]
mod tests_issue845_win32_record_gate;

#[cfg(test)]
#[path = "../tests-rs/test_issue684_paste_route.rs"]
mod tests_issue684_paste_route;

#[cfg(test)]
#[path = "../tests-rs/test_issue719_paste_buffer_bytes.rs"]
mod tests_issue719_paste_buffer_bytes;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_issue623_ctrl_digit.rs"]
mod tests_issue623_ctrl_digit;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_issue623_far_fkeys.rs"]
mod tests_issue623_far_fkeys;

#[cfg(test)]
#[path = "../tests-rs/test_copy_mode_parity_keys.rs"]
mod tests_copy_mode_parity_keys;

#[cfg(all(test, windows))]
#[path = "../tests-rs/test_issue722_goto_line.rs"]
mod tests_issue722_goto_line;

#[cfg(test)]
#[path = "../tests-rs/test_paste_no_server_stall.rs"]
mod tests_paste_no_server_stall;

#[cfg(test)]
#[path = "../tests-rs/test_issue783_prompt_edit_unify_server.rs"]
mod tests_issue783_prompt_edit_unify_server;

#[cfg(test)]
#[path = "../tests-rs/test_issue860_modifier_order.rs"]
mod tests_issue860_modifier_order;

#[cfg(test)]
#[path = "../tests-rs/test_sendkeys_confirm.rs"]
mod tests_sendkeys_confirm;
