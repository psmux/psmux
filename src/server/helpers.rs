use std::io;

use crate::format::expand_format_for_window;
use crate::render_state::ClientRenderOptions;
use crate::types::{AppState, Node, Window};
use crate::util::WinInfo;

/// Collect all leaf pane paths in tree order (for next/prev pane cycling).
pub(crate) fn collect_pane_paths_server(
    node: &Node,
    path: &mut Vec<usize>,
    panes: &mut Vec<Vec<usize>>,
) {
    match node {
        Node::Leaf(_) => {
            panes.push(path.clone());
        }
        Node::Split { children, .. } => {
            for (i, c) in children.iter().enumerate() {
                path.push(i);
                collect_pane_paths_server(c, path, panes);
                path.pop();
            }
        }
    }
}

/// The bytes that write remain-on-exit-format into a dead pane's screen, as
/// tmux's server_destroy_pane does (server-fn.c:403-417): the scroll region
/// back to the whole screen, the cursor to the bottom row, a line feed so the
/// text gets a line of its own, then `text` with its `#[...]` styles cut to
/// `cols` cells. `None` (an empty format) writes no text. Either way the
/// cursor is hidden (`wp->base.mode &= ~MODE_CURSOR`).
pub(crate) fn remain_on_exit_bytes(text: Option<&str>, rows: u16, cols: u16) -> String {
    let mut out = String::new();
    if let Some(text) = text {
        out.push_str(&format!("\x1b[r\x1b[{};1H\n", rows.max(1)));
        let mut room = cols as usize;
        for span in crate::style::parse_inline_styles(text, ratatui::style::Style::default()) {
            if room == 0 {
                break;
            }
            let mut piece = String::new();
            for c in span.content.chars() {
                let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                if w > room {
                    room = 0;
                    break;
                }
                room -= w;
                piece.push(c);
            }
            if !piece.is_empty() {
                // Each span carries its whole style (parse_inline_styles
                // folds every #[...] so far into it), and style_sgr only sets
                // what is on, so reset first: after #[bold]A#[default]B or
                // #[nobold], B must not stay bold.
                out.push_str("\x1b[0m");
                out.push_str(&crate::style::style_sgr(span.style));
                out.push_str(&piece);
            }
        }
        out.push_str("\x1b[0m");
    }
    out.push_str("\x1b[?25l");
    out
}

/// Write remain-on-exit-format on the bottom line of the pane `pane_id`,
/// which remain-on-exit has just kept dead. The format is the pane's own,
/// its window's, or the global one, expanded for that pane, so
/// `#{pane_dead_status}` and `#{t:pane_dead_time}` read its death.
pub(crate) fn write_remain_on_exit_text(app: &mut AppState, pane_id: usize) {
    let Some((win_idx, pos)) = crate::tree::find_pane_by_id_global(app, pane_id) else { return };
    let Some(window) = app.windows.get(win_idx) else { return };
    let Some(pane) = crate::tree::get_nth_pane(&window.root, pos) else { return };
    let format = crate::server::options::remain_on_exit_format(app, window, pane);
    let text = (!format.is_empty())
        .then(|| crate::format::expand_format_for_pane_by_id(&format, app, pane_id));
    let parser = pane.live_parser().clone();
    let Ok(mut parser) = parser.lock() else { return };
    let (rows, cols) = parser.screen().size();
    parser.process(remain_on_exit_bytes(text.as_deref(), rows, cols).as_bytes());
}

/// A key typed in a client reached the active pane: close it if it is dead
/// and remain-on-exit is `key` or `failed-key` for it, and say so, so the caller
/// drops the key.
///
/// tmux does this where a client's key is forwarded to the pane, for any key
/// but a mouse event or a paste (server-client.c:1411-1428): it sets the
/// pane's remain-on-exit to off and destroys the pane. psmux does the same by
/// turning the pane's own value off and handing it back to the reaper, which
/// closes it like any pane that exits under `off`, window and layout
/// included. `send-keys` never comes here, as in tmux (cmd-send-keys.c:96).
pub(crate) fn close_dead_key_pane(app: &mut AppState) -> bool {
    let global = app.remain_on_exit;
    let Some(window) = app.windows.get_mut(app.active_idx) else { return false };
    let window_remain = crate::server::options::win_remain_on_exit(window, global);
    let Some(pane) = crate::tree::active_pane_mut(&mut window.root, &window.active_path) else {
        return false;
    };
    // A pane in copy mode or a chooser takes the key itself: tmux looks it up
    // in the mode's table and drops it when nothing binds it
    // (server-client.c:1531-1538, :1684-1688), so it never reaches the dead
    // pane check at forward_key (:1690-1692). Overlays (a popup, a menu, a
    // confirm prompt) take it before that in tmux too. psmux's clock mode
    // also keeps the key; tmux's has no key table, so there a key would
    // close the dead pane.
    if !matches!(app.mode, crate::types::Mode::Passthrough) || !pane.dead {
        return false;
    }
    let remain = pane
        .pane_options
        .get("remain-on-exit")
        .and_then(|value| crate::types::RemainOnExit::parse(value))
        .unwrap_or(window_remain);
    if !remain.closes_on_key() {
        return false;
    }
    pane.pane_options.insert("remain-on-exit".to_string(), "off".to_string());
    pane.dead = false;
    true
}

/// The status line text for one `ERROR` reply line of a command typed at the
/// command prompt, or `None` for a line that is no error.
///
/// tmux's cmdq_error shows the error of a command whose client has a session
/// on that client's status line with its first letter in upper case
/// (cmd-queue.c:880-882 at tag 3.8). A command line that does not parse is
/// worded `command NAME: ERROR` first (cmd.c:534), NAME the command's full
/// name, for the errors args_parse gives (arguments.c:166-341); `command` is
/// the name the command was typed with, for that.
pub(crate) fn prompt_error_message(command: Option<&str>, reply: &str) -> Option<String> {
    let rest = reply.trim_end().strip_prefix("ERROR")?;
    let message = rest.strip_prefix(':').unwrap_or(rest).trim_start();
    if message.is_empty() {
        return None;
    }
    let parse_error = message.starts_with("unknown flag -")
        || message.starts_with("invalid flag -")
        || message.ends_with(" expects an argument")
        || message.ends_with(" argument must be a string")
        || message.starts_with("too few arguments")
        || message.starts_with("too many arguments");
    let message = match command.and_then(crate::cli::full_command_name) {
        Some(name) if parse_error => format!("command {}: {}", name, message),
        _ => message.to_string(),
    };
    Some(status_line_error(&message))
}

/// A command's error as the status line shows it: the first letter in upper
/// case, as cmdq_error does (cmd-queue.c:881 at tag 3.8), so
/// `can't find pane: %9` reads `Can't find pane: %9`.
pub(crate) fn status_line_error(message: &str) -> String {
    let mut chars = message.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The status line text for a popup of the command prompt's output that is
/// an error and nothing else, or `None` for one with any other line.
///
/// On the persistent connection a command's output opens a popup, and its
/// error opened one too; tmux shows the error on the status line instead
/// (cmd-queue.c:880-882). Only a popup made of `ERROR` lines alone counts,
/// so pane or buffer text that happens to start with `ERROR`
/// (capture-pane, show-buffer) still opens as text. Of several error lines
/// the last is shown, as each status_message_set replaces the one before.
pub(crate) fn popup_prompt_error(content: &str) -> Option<String> {
    let mut error = None;
    for line in content.lines().filter(|line| !line.trim().is_empty()) {
        error = Some(prompt_error_message(None, line)?);
    }
    error
}

/// A key press closes the status message, as in tmux, unless that message was
/// shown with `display-message -N` (status_message_set ignore_keys): then it
/// stays until its delay expires.
pub(crate) fn clear_status_message_on_key(app: &mut AppState) {
    let sticky = match (&app.status_message, app.status_message_ignore_keys) {
        (Some((_, shown_at, _)), Some(ignore_from)) => *shown_at == ignore_from,
        _ => false,
    };
    if !sticky {
        app.status_message = None;
        app.status_message_ignore_keys = None;
    }
}

/// The session's default key table: tmux `server_client_get_key_table`, the
/// `key-table` session option, root when unset or empty. A client goes back to
/// it after every key, and a key not bound in it is passed to the pane.
pub(crate) fn default_key_table(app: &AppState) -> &str {
    match app.builtin_text_options.get("key-table").map(|s| s.as_str()) {
        Some(t) if !t.is_empty() => t,
        _ => "root",
    }
}

/// The default key table for the attached client's state frame, left out when
/// it is root so frames stay the same size for everyone who never sets it.
pub(crate) fn append_default_key_table_json(table: &str, buf: &mut String) {
    if table == "root" || !buf.ends_with('}') { return; }
    buf.pop();
    buf.push_str(",\"default_key_table\":\"");
    buf.push_str(&json_escape_string(table));
    buf.push_str("\"}");
}

/// Whether the key table `table` exists, as tmux's key_bindings_get_table
/// with create 0 finds it: root, prefix, copy-mode and copy-mode-vi always
/// do, since tmux's default bindings fill them, and psmux keeps the copy
/// mode keys outside `key_tables`; any other table exists while it has
/// bindings, as does the session's own key-table.
pub(crate) fn key_table_exists(app: &AppState, table: &str) -> bool {
    matches!(table, "root" | "prefix" | "copy-mode" | "copy-mode-vi")
        || table == default_key_table(app)
        || app.key_tables.contains_key(table)
}

/// The `UnbindKey` request: unbind `key` from `table` (the prefix table when
/// none), or tmux's "table %s doesn't exist" (cmd-unbind-key.c:89-96 at
/// tag 3.8) when the table is none, leaving every table as it was.
pub(crate) fn unbind_key_request(app: &mut AppState, key: &str, table: Option<String>) -> Result<(), String> {
    let target = table.unwrap_or_else(|| "prefix".to_string());
    if !key_table_exists(app, &target) {
        return Err(format!("table {} doesn't exist", target));
    }
    if let Some(kc) = crate::config::parse_bind_key_string(key) {
        crate::config::unbind_key_in_table(app, &target, kc);
    }
    Ok(())
}

/// Resolve a `switch-client -T <table>` request against the live key tables.
///
/// Issue #640. tmux's `cmd_switch_client_exec` calls
/// `key_bindings_get_table(tablename, 0)` — create = 0 — and errors with
/// "table %s doesn't exist" when the table has no bindings, so a typo in the
/// table name is reported rather than latching a table that swallows the next
/// key forever.
///
/// `Ok(None)` means "back to the default table": `root` is what
/// `server_client_set_key_table(c, NULL)` resolves to, and it is stored as
/// `None` so `#{client_key_table}` keeps reporting `root`/`copy-mode-vi` from
/// the pane's own mode. `root` and `prefix` are always live in tmux, so they
/// are accepted even when the user deleted every binding in them.
pub(crate) fn resolve_switch_client_table(
    app: &AppState,
    table: &str,
) -> Result<Option<String>, String> {
    // `None` is the session's `key-table` (root unless set). Naming the
    // default table is the same as dropping back to it, and root always
    // exists, so with a non root default `-T root` latches root for one key.
    let default = default_key_table(app);
    if table == default {
        return Ok(None);
    }
    if table == "root" {
        return Ok(Some("root".to_string()));
    }
    if table == "prefix" || app.key_tables.contains_key(table) {
        return Ok(Some(table.to_string()));
    }
    Err(format!("table {} doesn't exist", table))
}

/// Serialize key_tables into a compact JSON array for syncing to the client.
/// Format: [{"t":"prefix","k":"x","c":"split-window -v","r":false}, ...]
pub(crate) fn serialize_bindings_json(app: &AppState) -> String {
    use crate::commands::format_action;
    use crate::config::format_key_binding;
    let mut out = String::from("[");
    let mut first = true;
    for (table_name, binds) in &app.key_tables {
        for bind in binds {
            if !first {
                out.push(',');
            }
            first = false;
            let key_str = json_escape_string(&format_key_binding(&bind.key));
            let cmd_str = json_escape_string(&format_action(&bind.action));
            let tbl_str = json_escape_string(table_name);
            out.push_str(&format!(
                "{{\"t\":\"{}\",\"k\":\"{}\",\"c\":\"{}\",\"r\":{}}}",
                tbl_str, key_str, cmd_str, bind.repeat
            ));
        }
    }
    out.push(']');
    out
}

/// Escape a string for embedding inside a JSON double-quoted value.
/// Handles backslashes, double-quotes, and control characters.
/// Append the copy-mode-line-numbers state fields to a JSON object buffer that
/// currently ends with `}`. Emits nothing when the option is unset or `off`.
/// Append `pane_border_type` to a frame when it is not the default `joined`.
/// The client lays the panes out with it (`tree::tiled_area`), so a frame that
/// leaves it out means joined borders.
pub(crate) fn append_pane_border_type_json(app: &AppState, buf: &mut String) {
    let Some(pbt) = app.builtin_text_options.get("pane-border-type") else { return };
    if pbt == "joined" || !buf.ends_with('}') { return; }
    buf.pop();
    buf.push_str(",\"pane_border_type\":\"");
    buf.push_str(&json_escape_string(pbt));
    buf.push_str("\"}");
}

/// Ships the option value, the active pane's scrollback size (for absolute /
/// hybrid numbering), and the optional gutter styles.
///
/// The scrollback size also ships whenever the client is in copy mode with the
/// option off, because the position indicator needs it as
/// `copy_position_limit` (tmux `window_copy_formats`, #702).
///
/// `copy_hide_position` rides along on the same condition, and only when it is
/// set, so an ordinary copy-mode frame carries no extra bytes for it (#704).
pub(crate) fn append_copy_ln_json(app: &AppState, buf: &mut String) {
    if !buf.ends_with('}') { return; }
    let cln = app.builtin_text_options.get("copy-mode-line-numbers").filter(|v| v.as_str() != "off");
    let in_copy = app.mode.in_copy();
    if cln.is_none() && !in_copy { return; }
    let hsize = app.windows.get(app.active_idx)
        .and_then(|win| crate::tree::active_pane(&win.root, &win.active_path))
        .and_then(|p| p.term.lock().ok().map(|g| g.screen().scrollback_filled()))
        .unwrap_or(0);
    buf.pop();
    buf.push_str(",\"copy_hsize\":");
    buf.push_str(&hsize.to_string());
    if app.copy_hide_position && in_copy {
        buf.push_str(",\"copy_hide_position\":true");
    }
    // The highlight styles ride along only when a copy-mode frame has
    // something to highlight and the user changed them (#694).
    if in_copy && (app.copy_mark.is_some() || app.copy_search_marks) {
        for (opt, key) in [
            ("copy-mode-match-style", "copy_mode_match_style"),
            ("copy-mode-current-match-style", "copy_mode_current_match_style"),
            ("copy-mode-mark-style", "copy_mode_mark_style"),
        ] {
            if let Some(st) = app.builtin_text_options.get(opt) {
                buf.push_str(",\"");
                buf.push_str(key);
                buf.push_str("\":\"");
                buf.push_str(&json_escape_string(st));
                buf.push('"');
            }
        }
    }
    let Some(cln) = cln else { buf.push('}'); return; };
    buf.push_str(",\"copy_mode_line_numbers\":\"");
    buf.push_str(&json_escape_string(cln));
    buf.push('"');
    if let Some(st) = app.builtin_text_options.get("copy-mode-line-number-style") {
        buf.push_str(",\"copy_mode_line_number_style\":\"");
        buf.push_str(&json_escape_string(st));
        buf.push('"');
    }
    if let Some(st) = app.builtin_text_options.get("copy-mode-current-line-number-style") {
        buf.push_str(",\"copy_mode_current_line_number_style\":\"");
        buf.push_str(&json_escape_string(st));
        buf.push('"');
    }
    buf.push('}');
}

/// Append the active window's floating-pane overlays to a JSON object buffer
/// that currently ends with `}`. Emits nothing when there are no floats.
pub(crate) fn append_floats_json(app: &AppState, buf: &mut String) {
    if !buf.ends_with('}') { return; }
    let frag = crate::popup::serialize_floats_json(app);
    if frag.is_empty() { return; }
    buf.pop();
    buf.push_str(&frag);
    buf.push('}');
}

/// Append the session's own name to a frame that currently ends with `}`.
///
/// Issue #7 batch D put it in the dump-state reply, but an attached client
/// receives most of its frames from the push path, which builds the same JSON
/// separately and had no such field. The client's `session_label` (default
/// status-left, `command-prompt -I '#S'`, the rename overlay's fallback) then
/// kept the port file base, `ns__name`, and never heard about a rename (#759
/// follow up). Both builders call this so the two frames cannot drift again.
pub(crate) fn append_session_name_json(name: &str, buf: &mut String) {
    if !buf.ends_with('}') { return; }
    buf.pop();
    buf.push_str(",\"session_name\":\"");
    buf.push_str(&json_escape_string(name));
    buf.push_str("\"}");
}

/// The key table a `switch-client -T` left the client in, for the attached
/// client's state frame. Absent means the default (root) table.
///
/// The attached client does its own key dispatch, so a table the SERVER set
/// (`switch-client -T` from the CLI, the command prompt, run-shell, a hook)
/// never reached it: `#{client_key_table}` said `mytbl` while the next key was
/// still looked up in root. tmux has one `c->keytable` that every one of those
/// routes writes and the key handler reads (cmd-switch-client.c:96,
/// server-client.c server_client_handle_key), so the client must learn it.
pub(crate) fn append_key_table_json(table: Option<&str>, buf: &mut String) {
    let Some(t) = table else { return };
    if !buf.ends_with('}') { return; }
    buf.pop();
    buf.push_str(",\"key_table\":\"");
    buf.push_str(&json_escape_string(t));
    buf.push_str("\"}");
}

pub(crate) fn json_escape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

/// Every status/style format that has to be expanded to build one render frame.
///
/// This exists because the DumpState handler and the server auto-push block in
/// `server/mod.rs` need the identical set of expansions, and for a while they
/// each had their own copy of the list. One copy was wrapped in an
/// [`crate::format::AsyncFormatGuard`] and the other was not, so `#()` in the
/// status bar spawned a process synchronously on the server event loop — the
/// same thread that delivers keystrokes to ConPTY — on every pane output burst.
/// With a `cmd /c` helper measured at 88ms and a loop that targets 1ms
/// iterations while PTY data flows, that alone was seconds of input lag per
/// second of typing.
///
/// The fix is structural: one list, one guard, owned by the function. Adding a
/// new render path can no longer reintroduce the bug, because there is nothing
/// left to remember to do.
pub(crate) struct StatusFormats {
    pub status_style: String,
    pub status_left: String,
    pub status_right: String,
    pub pane_border_style: String,
    pub pane_active_border_style: String,
    pub pane_border_hover_style: String,
    pub window_status_separator: String,
    pub window_status_style: String,
    pub window_status_current_style: String,
    pub mode_style: String,
    pub message_style: String,
    pub message_command_style: String,
    pub client_render_options: ClientRenderOptions,
    /// Pre-built JSON array for the multi-line status bar.
    pub status_format_json: String,
    /// Expanded `set-titles-string`, or `None` when `set-titles` is off. The
    /// client turns this into an OSC 0 for its host terminal.
    pub host_title: Option<String>,
}

/// The `status-format` lines the client draws, expanded, as a JSON array of
/// strings: element `i` for each status line `i`, and a missing element as
/// an empty string, which the client draws as a blank line (line 0 as the
/// default layout). tmux expands `status-format[i]` for each `i` below the
/// number of status lines and no other (status.c:269-300 at tag 3.8), so an
/// element past the last line costs nothing here however large its index.
/// Trailing missing lines are left off, so with no element set the array is
/// `[]` as before.
pub(crate) fn status_format_json(app: &AppState) -> String {
    let lines = app.status_lines.max(1) as u64;
    // Numbered elements alone: a named one is no line, as tmux reads
    // status-format line by line (status.c:277 at tag 3.8,
    // options_array_getv(o, "%u", i)).
    let Some((last, _)) = app
        .status_format
        .numbered()
        .take_while(|(index, _)| u64::from(*index) < lines)
        .last()
    else {
        return String::from("[]");
    };
    let mut sf = String::from("[");
    for i in 0..=last {
        if i > 0 {
            sf.push(',');
        }
        sf.push('"');
        if let Some(fmt_str) = app.status_format.get_index(i) {
            sf.push_str(&json_escape_string(&crate::format::expand_format(fmt_str, app)));
        }
        sf.push('"');
    }
    sf.push(']');
    sf
}

/// The status line's base style: status-style with status-fg and then
/// status-bg laid over it, each only when it names a colour, as tmux's
/// status_redraw does (status.c:248-254 at 3.8; COLOUR_DEFAULT counts both
/// `default` and `terminal` as none). The client reads a later `fg=` or `bg=`
/// over an earlier one, so appending them is the overlay.
pub(crate) fn status_line_style(app: &AppState, status_style: &str) -> String {
    let mut style = status_style.to_string();
    for (key, colour) in [("fg", &app.status_fg), ("bg", &app.status_bg)] {
        if colour != "default" && colour != "terminal" {
            if !style.is_empty() {
                style.push(',');
            }
            style.push_str(&format!("{}={}", key, colour));
        }
    }
    style
}

/// Expand every per-frame status/style format in one guarded pass.
///
/// `status_style` is passed in rather than read from `app` because both callers
/// hold it in a metadata cache that is only rebuilt on structural change.
///
/// Infallible by design: this runs once per rendered frame inside
/// `run_server`, where an `Err` would end the server and every pane with it.
/// A render option that escaped catalog validation degrades to its default
/// instead (the same fallback the client applies to a missing field).
pub(crate) fn expand_status_formats(
    app: &AppState,
    status_style: &str,
) -> StatusFormats {
    use crate::format::expand_format;
    // The one guard. Everything below expands #() asynchronously against the
    // TTL cache instead of blocking the event loop.
    let _async_fmt = crate::format::AsyncFormatGuard::new();
    // #648: pane-border-indicators is a WINDOW option. The frame draws the
    // active window's borders, so the active window's own entry wins over the
    // server wide one.
    let pane_border_indicators = crate::server::options::window_local_option(
        app,
        app.active_idx,
        "pane-border-indicators",
    )
    .or_else(|| {
        app.builtin_text_options
            .get("pane-border-indicators")
            .map(String::as_str)
    })
    .unwrap_or(crate::pane_border::INDICATORS_DEFAULT);
    let pane_border_indicators =
        crate::pane_border::PaneBorderIndicators::parse(pane_border_indicators)
            .unwrap_or_else(|e| {
                if crate::debug_log::server_log_enabled() {
                    crate::debug_log::server_log(
                        "render",
                        &format!("{e}; falling back to the default"),
                    );
                }
                crate::pane_border::PaneBorderIndicators::default()
            });
    StatusFormats {
        status_style: status_line_style(app, &expand_format(status_style, app)),
        status_left: expand_format(&app.status_left, app),
        status_right: expand_format(&app.status_right, app),
        pane_border_style: expand_format(&app.pane_border_style, app),
        pane_active_border_style: expand_format(&app.pane_active_border_style, app),
        pane_border_hover_style: expand_format(&app.pane_border_hover_style, app),
        window_status_separator: expand_format(&app.window_status_separator, app),
        window_status_style: expand_format(&app.window_status_style, app),
        window_status_current_style: expand_format(&app.window_status_current_style, app),
        mode_style: expand_format(&app.mode_style, app),
        message_style: expand_format(&app.message_style, app),
        message_command_style: expand_format(&app.message_command_style, app),
        client_render_options: ClientRenderOptions {
            status_left_style: Some(expand_format(&app.status_left_style, app)),
            status_right_style: Some(expand_format(&app.status_right_style, app)),
            window_status_activity_style: Some(expand_format(
                &app.window_status_activity_style,
                app,
            )),
            window_status_bell_style: Some(expand_format(
                &app.window_status_bell_style,
                app,
            )),
            window_status_last_style: Some(expand_format(
                &app.window_status_last_style,
                app,
            )),
            window_style: Some(expand_format(
                app.builtin_text_options.get("window-style").map(String::as_str).unwrap_or(""),
                app,
            )),
            window_active_style: Some(expand_format(
                app.builtin_text_options
                    .get("window-active-style")
                    .map(String::as_str)
                    .unwrap_or(""),
                app,
            )),
            pane_border_indicators: Some(pane_border_indicators),
            // Only travels when the user actually set the option, so the
            // default configuration adds nothing to every render frame.
            // In index order, the order the width table is built in, so the
            // client lets the same element win as the server.
            codepoint_widths: if app.codepoint_widths.is_empty() {
                None
            } else {
                Some(app.codepoint_widths.iter().map(|(_, entry)| entry.to_string()).collect())
            },
            // The elements in index order, the order tmux applies them in
            // (tty-term.c tty_term_apply_overrides).
            terminal_overrides: if app.terminal_overrides.is_empty() {
                None
            } else {
                Some(app.terminal_overrides.iter().map(|(_, entry)| entry.to_string()).collect())
            },
            // Only travels when the user changed the option, so the default
            // configuration adds nothing to every render frame.
            terminal_features: crate::option_array::spec("terminal-features")
                .filter(|spec| !app.terminal_features.holds_default(spec))
                .map(|_| app.terminal_features.values()),
            word_separators: Some(app.word_separators.clone()),
            // Only the numbered elements: tmux reads user-keys by number from
            // 0 to KEYC_NUSER (tty-keys.c:533-540), so a named element is
            // never a key; user_keys::matchable also leaves out an empty one
            // and one holding U+FFFD.
            user_keys: {
                let keys: Vec<(u32, String)> = app
                    .user_keys
                    .numbered()
                    .filter(|(n, s)| crate::user_keys::matchable(*n, s))
                    .map(|(n, s)| (n, s.to_string()))
                    .collect();
                (!keys.is_empty()).then_some(keys)
            },
            status_keys_vi: (app.builtin_text_options.get("status-keys").map(String::as_str) == Some("vi")).then_some(true),
        },
        status_format_json: status_format_json(app),
        // set-titles-string was expanded outside the guard on BOTH paths, so it
        // blocked even where the rest of the bar did not. It belongs here.
        host_title: if app.set_titles {
            let fmt = if app.set_titles_string.is_empty() {
                "#S:#I:#W"
            } else {
                app.set_titles_string.as_str()
            };
            Some(expand_format(fmt, app))
        } else {
            None
        },
    }
}

/// Append typed client-render options to a buffer ending in `}`.
///
/// # Errors
///
/// Returns an error if `buf` is not a JSON object or the options cannot be
/// serialized as one.
pub(crate) fn append_client_render_options_json(
    buf: &mut String,
    options: &ClientRenderOptions,
) -> io::Result<()> {
    if !buf.ends_with('}') {
        return Err(io::Error::other(
            "render-state JSON does not end with an object delimiter",
        ));
    }
    let encoded = serde_json::to_string(options).map_err(io::Error::other)?;
    let fields = encoded
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))
        .ok_or_else(|| io::Error::other("client render options are not an object"))?;
    if fields.is_empty() {
        return Ok(());
    }
    buf.pop();
    buf.push(',');
    buf.push_str(fields);
    buf.push('}');
    Ok(())
}

/// Build windows JSON with pre-expanded tab_text for each window.
/// The tab_text is the fully expanded window-status-format / window-status-current-format.
pub(crate) fn list_windows_json_with_tabs(app: &AppState) -> io::Result<String> {
    // This expands window-status-format once per window, so synchronous #()
    // work here would multiply with the window count.
    let _async_fmt = crate::format::AsyncFormatGuard::new();
    let mut v: Vec<WinInfo> = Vec::new();
    for (i, w) in app.windows.iter().enumerate() {
        let is_active = i == app.active_idx;
        // #648: window-status-format, its -current- twin and the five window
        // status styles are WINDOW options. Each window's own entry wins over
        // the server wide one; `window_local_option` borrows, so a window that
        // set nothing (every window, until someone writes to one) costs no
        // allocation on this per-frame path.
        let local = |name: &str| crate::server::options::window_local_option(app, i, name);
        let fmt = if is_active {
            local("window-status-current-format")
                .unwrap_or(&app.window_status_current_format)
        } else {
            local("window-status-format").unwrap_or(&app.window_status_format)
        };
        let tab = expand_format_for_window(fmt, app, i);
        let owned = |name: &str| local(name).map(|value| expand_format_for_window(value, app, i));
        v.push(WinInfo {
            id: w.id,
            name: w.name.clone(),
            active: is_active,
            activity: w.activity_flag,
            bell: w.bell_flag,
            last: app.last_window_pos() == Some(i),
            tab_text: tab,
            ps_status: crate::program_status::window_status(w),
            // Records stay out of the frame JSON: no client reads them, and
            // 64 records with full titles and messages made every pushed frame
            // about 150 KB. `list-windows -J` carries them for inspection.
            ps_panes: Vec::new(),
            idx: app.win_display_index(i),
            ws_style: owned("window-status-style"),
            wsc_style: owned("window-status-current-style"),
            wsa_style: owned("window-status-activity-style"),
            wsb_style: owned("window-status-bell-style"),
            wsl_style: owned("window-status-last-style"),
        });
    }
    serde_json::to_string(&v)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("json error: {e}")))
}

/// Refresh cached tabs/records when live status changes without structural changes.
pub(crate) fn refresh_program_status_tabs(
    app: &AppState,
    cached_version: &mut u64,
    cached_windows: &mut String,
) -> io::Result<bool> {
    let version = crate::program_status::version(app);
    if version == *cached_version { return Ok(false); }
    *cached_windows = list_windows_json_with_tabs(app)?;
    *cached_version = version;
    Ok(true)
}

/// Sum data_version counters across all panes in the active window.
/// Whether the automatic rename walk (a process table snapshot per window) is
/// due for a pane, tmux `names.c:66` style: only when the window has produced
/// output since the last check, and at most once per throttle interval.
///
/// The check runs inside the `dump-state` request handler, so before #658 it
/// ran only when a client asked for a frame, which an idle client never did.
/// The #658 idle floor makes an attached client ask once a second, and without
/// this gate every one of those requests walked the process table for every
/// window: the cross terminal gate measured server plus client idle CPU at
/// 3.7 percent of a core against 0.78 the same morning on the build before the
/// floor (sweep 2026-09-16_02-02-11, T7). tmux answers the same question with
/// `PANE_CHANGED`: no output since the last check means nothing to rename.
///
/// `last_output` is the window's last output stamp (advanced by
/// `check_window_activity`, which runs earlier in the same request), and
/// `last_check` is the pane's stamp from the previous walk.
pub(crate) fn window_name_check_due(
    last_output: std::time::Instant,
    last_check: std::time::Instant,
    throttle_ms: u128,
) -> bool {
    if last_output <= last_check {
        return false;
    }
    last_check.elapsed().as_millis() >= throttle_ms
}

/// `window_name_check_due` for a window, also counting output the activity
/// check has not seen yet: `last_output_time` only moves when
/// `check_window_activity` runs (a frame request, or once a second), so on its
/// own it made a rename wait up to a second longer than the throttle (#1162).
pub(crate) fn window_name_check_due_for(win: &Window, last_check: std::time::Instant) -> bool {
    if last_check.elapsed().as_millis() < 1000 {
        return false;
    }
    window_printed_since(win, last_check)
}

/// Whether the window may have printed after `at`. Output the activity check
/// has not seen yet has no time, so it counts.
pub(crate) fn window_printed_since(win: &Window, at: std::time::Instant) -> bool {
    win.last_output_time > at || window_data_version(win) != win.last_seen_version
}

/// automatic-rename's answer for a pane from its foreground lookup (#1162).
///
/// `found` is the child program, if any. With one, the window takes its name
/// and the pane is remembered as named after a child. With none, a window
/// that was named after a child goes back to the pane's own process (`own`,
/// asked only then): the program exited and the shell is in front again,
/// which tmux shows. A window never named after a child keeps its name, so a
/// session started with a command does not flash to the shell name before
/// that command's process appears (#229). `None`: leave the name alone.
pub(crate) fn auto_rename_answer(
    named_from_child: &mut std::collections::HashSet<usize>,
    pane_id: usize,
    found: Option<String>,
    own: impl FnOnce() -> Option<String>,
) -> Option<String> {
    match found {
        Some(name) => {
            named_from_child.insert(pane_id);
            Some(name)
        }
        None if named_from_child.remove(&pane_id) => own(),
        None => None,
    }
}

/// When a name check counts as made: the time of the process table it read,
/// not the time it ran (#1162). A check on a table older than the pane's
/// output then stays owed (`window_name_check_due_for`) and runs again once
/// the background refresh has landed. Never earlier than 900 ms ago, so a
/// table that stays stale (a failing refresh) costs a retry every 100 ms at
/// most, not one per loop iteration. `None` (no table cached, the lookup
/// walked inline) is fresh: `now`.
pub(crate) fn name_check_dated_by_table(
    now: std::time::Instant,
    table_at: Option<std::time::Instant>,
) -> std::time::Instant {
    match table_at {
        Some(at) => {
            let floor = now.checked_sub(std::time::Duration::from_millis(900)).unwrap_or(now);
            at.max(floor).min(now)
        }
        None => now,
    }
}

/// Remember whether the name check just made read a process table older than
/// the window's last output (#1192).
///
/// `name_check_dated_by_table` alone lost such a check: its 900 ms floor is
/// later than the output when the program started and printed within 100 ms
/// of the previous check, so the check counted as made after the output. The
/// refresh it had asked for landed some 10 ms later, and nothing read it: the
/// window kept the shell's name until the program printed again. Quick
/// programs on a quick machine hit it every time.
///
/// The floor still sets the pace: a table that stays stale is asked for every
/// 100 ms at most. A table newer than the output settles it, so a quiet
/// window costs nothing.
pub(crate) fn note_name_check_table(
    stale: &mut std::collections::HashSet<usize>,
    pane_id: usize,
    table_at: Option<std::time::Instant>,
    last_output: std::time::Instant,
) {
    if table_at.is_some_and(|at| at < last_output) {
        stale.insert(pane_id);
    } else {
        stale.remove(&pane_id);
    }
}

/// `window_name_check_due_for` for the window's pane `p`, or its last check
/// read a table from before the output (`note_name_check_table`). Both wait
/// for the same throttle.
pub(crate) fn pane_name_check_due(
    win: &Window,
    p: &crate::types::Pane,
    stale: &std::collections::HashSet<usize>,
) -> bool {
    window_name_check_due_for(win, p.last_title_check)
        || (stale.contains(&p.id) && p.last_title_check.elapsed().as_millis() >= 1000)
}

/// Is a window's name check owed now? The same conditions the rename loop
/// applies before its process table walk, without the walk, so the server
/// loop can ask this every second.
///
/// The rename runs when a client asks for a frame, and a check that comes
/// within the throttle of the previous one is skipped. A program that draws
/// once and then waits (nvim at startup, the shell prompt after nvim exits)
/// left no later trigger, so the name stayed stale until the next output,
/// usually the next key press (#1162). tmux queues a timer for the skipped
/// check (names.c `name_time_callback`); the server loop asks this on every
/// iteration instead (a few atomic loads per window, no process walk).
pub(crate) fn window_name_check_pending(app: &AppState) -> bool {
    if app.mode.in_copy() {
        return false;
    }
    let global_auto = app.automatic_rename;
    app.windows.iter().any(|w| {
        if w.manual_rename {
            return false;
        }
        if !crate::server::options::win_flag(w, "automatic-rename", global_auto) && !app.allow_rename {
            return false;
        }
        crate::tree::active_pane(&w.root, &w.active_path)
            .is_some_and(|p| !p.dead && pane_name_check_due(w, p, &app.name_check_stale))
    })
}

pub(crate) fn combined_data_version(app: &AppState) -> u64 {
    let mut v = crate::program_status::version(app);
    v = v.wrapping_add(((!app.host_events.is_empty()) as u64).wrapping_mul(0x7501_9001));
    fn walk(node: &Node, v: &mut u64) {
        match node {
            Node::Leaf(p) => {
                *v = v.wrapping_add(p.data_version.load(std::sync::atomic::Ordering::Acquire));
            }
            Node::Split { children, .. } => {
                for c in children {
                    walk(c, v);
                }
            }
        }
    }
    if let Some(win) = app.windows.get(app.active_idx) {
        walk(&win.root, &mut v);
    }
    // #658: which window those counters came from is part of the identity of
    // the frame they describe. Without this term the sum for window 0 and the
    // sum for window 1 are the same number whenever their panes are equally
    // idle, so the version guard on the "NC" fast path could not tell a window
    // switch from no change at all. Mixed into a distinct field so it cannot
    // cancel against a pane counter.
    v = v.wrapping_add((app.active_idx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    // A command prompt request opening or closing is a new frame for the
    // client it targets (#789 follow up), whichever route queued it: a hook
    // queues one with no request handler around it to mark the state dirty.
    let prompt_term = app.prompt_request.as_ref().map_or(0u64, |r| r.id.wrapping_add(1));
    v = v.wrapping_add(prompt_term.wrapping_mul(0xC2B2_AE3D_27D4_EB4F));
    // Include per-window status flags so non-active windows changing their
    // bell/activity/silence state forces a frame emission. Without this, the
    // status bar shows the bell or activity indicator only after some
    // incidental repaint trigger like a mouse move or window switch (#162).
    for (i, w) in app.windows.iter().enumerate() {
        let bits = (w.bell_flag as u64) | ((w.activity_flag as u64) << 1) | ((w.silence_flag as u64) << 2);
        v = v.wrapping_add(bits.wrapping_mul(0x50011).wrapping_add(i as u64));
    }
    // Include mode discriminant so overlay state changes (PopupMode, MenuMode,
    // ConfirmMode, PaneChooser, ClockMode) always invalidate the cached version.
    // Without this, the NC optimization could return stale frames that lack
    // overlay fields, causing overlays to not render on the client.
    let mode_tag: u64 = match &app.mode {
        crate::types::Mode::Passthrough => 0,
        crate::types::Mode::Prefix { .. } => 1,
        crate::types::Mode::CopyMode => 2,
        crate::types::Mode::CopySearch { .. } => 3,
        crate::types::Mode::ClockMode => 4,
        crate::types::Mode::PopupMode { .. } => 5,
        crate::types::Mode::ConfirmMode { .. } => 6,
        crate::types::Mode::MenuMode { .. } => 7,
        crate::types::Mode::PaneChooser { .. } => 8,
        crate::types::Mode::BufferChooser { .. } => 9,
        crate::types::Mode::CopyGoto { .. } => 11,
        crate::types::Mode::CopyCommandPrompt(_) => 12,
        _ => 10,
    };
    v = v.wrapping_add(mode_tag.wrapping_mul(0x1_0000_0000));
    // Include zoom state so toggling zoom always invalidates the cached
    // frame, even when no PTY data has changed (issue #125).
    // Check per-window zoom state — each window tracks zoom independently.
    for (wi, w) in app.windows.iter().enumerate() {
        if w.zoom_saved.is_some() {
            v = v.wrapping_add(0x8000_0000_0000_u64.wrapping_add(wi as u64));
        }
    }
    // Include client prefix state so the status bar re-renders
    // immediately when the prefix key is pressed/released (issue #126).
    if app.client_prefix_active {
        v = v.wrapping_add(0x4000_0000_0000);
    }
    // Include copy mode cursor position and scroll offset so cursor
    // movement and scrolling in copy mode always invalidate the cached
    // frame.  Without this, keyboard navigation in copy mode produces
    // no visible change because the server returns NC (no change).
    // The cursor and the anchor weigh every coordinate differently: with the
    // columns added plain, `o` (other-end) swapping the two ends of a one row
    // selection left the sum unchanged, the poll was answered NC and the
    // cursor stayed drawn on the old end (disc694 section 7).
    if let Some((r, c)) = app.copy_pos {
        v = v.wrapping_add((r as u64).wrapping_mul(0x10001).wrapping_add((c as u64).wrapping_mul(0x7F4A_7C15)));
    }
    v = v.wrapping_add((app.copy_scroll_offset as u64).wrapping_mul(0x20003));
    // The selection's shape and the position indicator are drawn too: a
    // V or a rectangle toggle that keeps both ends must not read as NC.
    let shape: u64 = match app.copy_selection_mode {
        crate::types::SelectionMode::Char => 0,
        crate::types::SelectionMode::Line => 1,
        crate::types::SelectionMode::Rect => 2,
    };
    v = v.wrapping_add(shape.wrapping_mul(0x6A09_E667_F3BC_C909));
    if app.copy_hide_position {
        v = v.wrapping_add(0xBB67_AE85_84CA_A73B);
    }
    if let Some((ar, ac)) = app.copy_anchor {
        v = v.wrapping_add((ar as u64).wrapping_mul(0x30007).wrapping_add((ac as u64).wrapping_mul(0x2545_F491_4F6C_DD1D)));
    }
    // Include status_message content so the search prompt refreshes per
    // keystroke while the user is typing in copy-mode search (#335).
    if let Some((ref msg, _, _)) = app.status_message {
        v = v.wrapping_add((msg.len() as u64).wrapping_mul(0x40009));
        if let Some(b) = msg.as_bytes().last() {
            v = v.wrapping_add(*b as u64);
        }
    }
    v
}

/// Per-window data version for activity detection
pub(crate) fn window_data_version(win: &Window) -> u64 {
    let mut v = 0u64;
    fn walk(node: &Node, v: &mut u64) {
        match node {
            Node::Leaf(p) => {
                *v = v.wrapping_add(p.data_version.load(std::sync::atomic::Ordering::Acquire));
            }
            Node::Split { children, .. } => {
                for c in children {
                    walk(c, v);
                }
            }
        }
    }
    walk(&win.root, &mut v);
    v
}

/// What one `check_window_activity` pass did.
pub(crate) struct WindowAlerts {
    /// The alert hooks to run, one for each flag the pass newly set.
    pub hooks: Vec<&'static str>,
    /// Whether any window's bell, activity or silence flag changed. The
    /// window list a frame carries is cached with each tab's expanded
    /// window-status-format and its flags, so the caller must rebuild it,
    /// as tmux redraws the status line when it sets a flag
    /// (alerts.c:202-204, server_status_session).
    pub flags_changed: bool,
}

fn alert_flags(win: &Window) -> (bool, bool, bool) {
    (win.bell_flag, win.activity_flag, win.silence_flag)
}

/// Check non-active windows for output activity and set their activity_flag.
/// Also checks bell_pending on all panes and sets window bell_flag,
/// and checks monitor-silence timeout to set silence_flag.
pub(crate) fn check_window_activity(app: &mut AppState) -> WindowAlerts {
    drain_host_events(app);
    let active = app.active_idx;
    let bell_action = app.bell_action.clone();
    let mut triggered_hooks: Vec<&'static str> = Vec::new();
    let mut flags_changed = false;
    let mut forward_bell = false;

    // #648: monitor-activity and monitor-silence are WINDOW options, so each
    // window's alert rules come from its own table with the session-wide value
    // as the parent, rather than once for the whole server as it used to be.
    let attached = app.attached_clients > 0;
    let global_monitor_activity = app.monitor_activity;
    let global_monitor_silence = app.monitor_silence;

    for (i, win) in app.windows.iter_mut().enumerate() {
        // Resolved per window inside the loop from the window's own table, so
        // this tick path allocates nothing.
        let monitor_activity =
            crate::server::options::win_flag(win, "monitor-activity", global_monitor_activity);
        let monitor_silence_secs =
            crate::server::options::win_number(win, "monitor-silence", global_monitor_silence);
        let flags_before = alert_flags(win);
        // ── Bell detection: check all panes for pending bells ──
        let has_bell = check_pane_bells(&win.root);
        if has_bell && i != active {
            // Apply bell-action: "any" = always, "current" = only active (skip),
            // "other" = only non-active (this path), "none" = never
            match bell_action.as_str() {
                "any" | "other" => {
                    if !win.bell_flag {
                        win.bell_flag = true;
                        triggered_hooks.push("alert-bell");
                    }
                    forward_bell = true;
                }
                _ => {} // "none" or "current" — don't flag non-active windows
            }
        } else if has_bell && i == active {
            match bell_action.as_str() {
                "any" | "current" => {
                    if !win.bell_flag {
                        win.bell_flag = true;
                        triggered_hooks.push("alert-bell");
                    }
                    forward_bell = true;
                }
                _ => {}
            }
        }

        // ── Activity detection ──
        if i == active && attached {
            // Active window with a client viewing it: alerts are seen the
            // moment they happen, so clear the flags (tmux clears alerts when
            // the window is current in an attached session). #559: a DETACHED
            // session must NOT take this path — tmux keeps accumulating
            // alert flags (including monitor-silence) on the current window
            // of a detached session, and scripts read them via list-windows.
            win.activity_flag = false;
            win.bell_flag = false;
            win.silence_flag = false;
            // #559: the old order assigned last_seen_version BEFORE comparing,
            // so the comparison below was always false and last_output_time
            // never advanced for the active window. Switching away from a
            // just-active window then tripped monitor-silence instantly
            // because its last_output_time was stale.
            let cur = window_data_version(win);
            if cur != win.last_seen_version {
                win.last_output_time = std::time::Instant::now();
            }
            win.last_seen_version = cur;
            flags_changed |= alert_flags(win) != flags_before;
            continue;
        }
        let cur = window_data_version(win);
        if cur != win.last_seen_version {
            if monitor_activity && !win.activity_flag {
                win.activity_flag = true;
                triggered_hooks.push("alert-activity");
            }
            win.last_output_time = std::time::Instant::now();
            win.silence_flag = false; // Reset silence on new output
            win.last_seen_version = cur;
        }

        // ── Silence detection ──
        if monitor_silence_secs > 0 {
            let elapsed = win.last_output_time.elapsed().as_secs();
            if elapsed >= monitor_silence_secs && !win.silence_flag {
                win.silence_flag = true;
                triggered_hooks.push("alert-silence");
            }
        }
        flags_changed |= alert_flags(win) != flags_before;
    }
    if forward_bell {
        app.bell_forward = true;
    }
    WindowAlerts { hooks: triggered_hooks, flags_changed }
}

/// Propagate OSC 0/2 titles from the vt100 parser to pane.title for all windows.
/// tmux updates pane_title immediately when the child sends an OSC 0 or OSC 2
/// escape sequence, gated by the allow-set-title option. In psmux, the vt100
/// parser stores the title but we must explicitly copy it to pane.title.
/// Returns true if any pane title changed (i.e. state is dirty).
pub(crate) fn propagate_osc_titles(app: &mut AppState) -> bool {
    let allow_set_title = app.allow_set_title;
    if !allow_set_title {
        return false;
    }
    let mut dirty = false;
    for win in app.windows.iter_mut() {
        propagate_osc_titles_in_tree(&mut win.root, &mut dirty);
    }
    dirty
}

/// Read the active pane's most recent OSC 9;4 progress indicator state.
/// Returns `Some((state, value))` when a progress sequence has been received,
/// where state ∈ 0..=4 (0=hide, 1=default, 2=error, 3=indeterminate, 4=warning)
/// and value ∈ 0..=100. Used by the dump-state builder so the client can
/// re-emit OSC 9;4 to the host terminal (issue #269). `None` reaches the client
/// as no field, which it reads as hidden.
///
/// From the live parser, as tmux reads `wp->base` (server-client.c:2666 at tag
/// 3.8), so copy mode does not freeze it, and a dead pane keeps its value until
/// a respawn, also measured from tmux 3.8.
pub(crate) fn active_pane_progress(app: &AppState) -> Option<(u8, u8)> {
    let win = app.windows.get(app.active_idx)?;
    let pane = crate::tree::active_pane(&win.root, &win.active_path)?;
    let parser = pane.live_parser().lock().ok()?;
    parser.screen().progress()
}

/// Viewport-relative descriptor for one sixel image visible in a pane, emitted
/// into each leaf's dump-state JSON (see the sixel design, section 3a).  The
/// blob itself is shipped once by id (M4); this carries only position + size so
/// the client can place and clip it.  `row` is relative to the client viewport
/// top and MAY be negative when an image straddles the top edge (the client
/// culls partially-visible images); all other fields are non-negative.
pub(crate) struct ImageDesc {
    /// Stable per-`Screen` image id (matches `image_blobs` key shipped by M4).
    pub id: u64,
    /// Row of the image's top-left cell relative to the viewport top; signed
    /// because an image anchored above the viewport can still be partly visible.
    pub row: i32,
    /// Column of the image's top-left cell (grid column, always >= 0).
    pub col: u16,
    /// Image width in pixels.
    pub pw: u32,
    /// Image height in pixels.
    pub ph: u32,
    /// Image width in cells.
    pub cw: u16,
    /// Image height in cells.
    pub ch: u16,
    /// The image's cells text has since been written over, as runs of
    /// `[row, col, len]` in the image's own cells; the client leaves them out.
    pub erased: Vec<[u16; 3]>,
    /// The ids of the older images this one hid whole when it was drawn
    /// (`SixelImage::hid`).
    pub hid: Vec<u64>,
}

/// The cells of `img` text has been written over, as `[row, col, len]` runs.
pub(crate) fn erased_runs(img: &vt100::SixelImage) -> Vec<[u16; 3]> {
    let mut runs = Vec::new();
    if img.erased.is_empty() {
        return runs;
    }
    for row in 0..img.cell_height {
        let mut col = 0;
        while col < img.cell_width {
            if !img.is_erased(row, col) {
                col += 1;
                continue;
            }
            let start = col;
            while col < img.cell_width && img.is_erased(row, col) {
                col += 1;
            }
            runs.push([row, start, col - start]);
        }
    }
    runs
}

/// Gather the sixel images of `screen` that intersect the visible viewport,
/// converting each image's absolute `anchor_line` into a row relative to the
/// client viewport (accounting for the current scrollback offset `scroll_off`
/// and `last_rows` viewport height).  Only images owned by the currently-active
/// grid whose row-span `[row, row + cell_height)` intersects `[0, last_rows)`
/// are returned (server-side viewport cull).  Mirrors `active_pane_progress`:
/// the caller holds the pane mutex and passes `parser.screen()`.
pub(crate) fn visible_pane_images(
    screen: &vt100::Screen,
    last_rows: u16,
    scroll_off: usize,
) -> Vec<ImageDesc> {
    let on_alt = screen.alternate_screen();
    // Absolute line at viewport row 0 (offset 0), minus the current scroll
    // offset, is the absolute line currently shown at viewport row 0.
    let top_line = screen.drawing_top_line() as i64;
    let scroll_off = i64::try_from(scroll_off).unwrap_or(i64::MAX);
    let last_rows = i64::from(last_rows);
    let mut out = Vec::new();
    for img in screen.images() {
        // Only images on the grid the client is currently viewing are placeable.
        if img.on_alt != on_alt {
            continue;
        }
        let vrow = img.anchor_line as i64 - (top_line - scroll_off);
        let ch = i64::from(img.cell_height);
        // Cull images whose row-span does not intersect the visible rows.
        if vrow + ch <= 0 || vrow >= last_rows {
            continue;
        }
        out.push(ImageDesc {
            id: img.id,
            row: i32::try_from(vrow)
                .unwrap_or(if vrow < 0 { i32::MIN } else { i32::MAX }),
            col: img.anchor_col,
            pw: img.px_width,
            ph: img.px_height,
            cw: img.cell_width,
            ch: img.cell_height,
            erased: erased_runs(img),
            hid: img.hid.clone(),
        });
    }
    out
}

/// Gather `(id, raw)` for every sixel image currently VISIBLE in the active
/// window's panes, so the dump-state builder can ship each blob's bytes once
/// (M4).  Walks exactly the panes the layout serialiser covers
/// (`app.windows[active_idx].root`) and applies the SAME per-pane visibility as
/// `dump_layout_json_fast::write_node`: only the active pane scrolls back while
/// the session is in copy mode, all others use scroll offset 0.  Reuses
/// [`visible_pane_images`] for the viewport/alt cull so the set of ids here is
/// identical to the descriptors emitted per leaf; the caller then filters out
/// ids already in `shipped_image_ids` and base64-encodes the survivors.
/// The ids of every sixel image any pane of any window still holds.
pub(crate) fn all_image_ids(app: &AppState) -> std::collections::HashSet<u64> {
    fn walk(node: &Node, out: &mut std::collections::HashSet<u64>) {
        match node {
            Node::Leaf(p) => {
                if let Ok(parser) = p.term.lock() {
                    out.extend(parser.screen().images().iter().map(|img| img.id));
                }
            }
            Node::Split { children, .. } => {
                for c in children {
                    walk(c, out);
                }
            }
        }
    }
    let mut out = std::collections::HashSet::new();
    for w in &app.windows {
        walk(&w.root, &mut out);
    }
    out
}

pub(crate) fn visible_image_blobs(app: &AppState) -> Vec<(u64, Vec<u8>)> {
    let mut out: Vec<(u64, Vec<u8>)> = Vec::new();
    let win = match app.windows.get(app.active_idx) {
        Some(w) => w,
        None => return out,
    };
    let in_copy = matches!(
        app.mode,
        crate::types::Mode::CopyMode | crate::types::Mode::CopySearch { .. }
    );
    let scroll_off = app.copy_scroll_offset;
    let mut path: Vec<usize> = Vec::new();
    collect_image_blobs_in_node(
        &win.root,
        &mut path,
        &win.active_path,
        in_copy,
        scroll_off,
        &mut out,
    );
    out
}

fn collect_image_blobs_in_node(
    node: &Node,
    cur_path: &mut Vec<usize>,
    active_path: &[usize],
    in_copy: bool,
    scroll_off: usize,
    out: &mut Vec<(u64, Vec<u8>)>,
) {
    match node {
        Node::Leaf(p) => {
            if p.dead {
                return;
            }
            let parser = match p.term.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let screen = parser.screen();
            let is_active = cur_path.as_slice() == active_path;
            let img_scroll_off = if is_active && in_copy { scroll_off } else { 0 };
            let descs = visible_pane_images(screen, p.last_rows, img_scroll_off);
            if descs.is_empty() {
                return;
            }
            let visible: std::collections::HashSet<u64> = descs.iter().map(|d| d.id).collect();
            for img in screen.images() {
                if visible.contains(&img.id) {
                    out.push((img.id, img.raw.clone()));
                }
            }
        }
        Node::Split { children, .. } => {
            for (i, c) in children.iter().enumerate() {
                cur_path.push(i);
                collect_image_blobs_in_node(c, cur_path, active_path, in_copy, scroll_off, out);
                cur_path.pop();
            }
        }
    }
}

/// Ingest one staged pane OSC 52 payload: paste buffer plus client forward.
///
/// tmux (input.c input_osc_52_parse) accepts a pane initiated OSC 52 only on
/// `set-clipboard on`: it then forwards it to the host terminal AND adds it
/// to the paste buffer stack via paste_add, server side during input parsing,
/// whether or not a client is attached. On `external` and `off` tmux drops
/// the sequence entirely; `external` only lets tmux's own copies (copy mode,
/// set-buffer -w) set the terminal clipboard.
///
/// psmux matches the buffer half (only `on` adds a buffer, #771) and keeps
/// one deliberate difference: on `external`, the default, the payload is
/// still forwarded, because that forward is how an application's clipboard
/// write (nvim, an agent CLI) reaches the Windows clipboard through the
/// attached client. `off` forwards nothing.
///
/// The one-shot `clipboard_osc52` forward slot is OVERWRITTEN with the
/// newest payload: a clipboard collapse must keep the latest write, and in a
/// detached session the slot would otherwise wedge on the first never
/// delivered payload and serve stale content when a client finally attaches
/// (on `on` every payload still lands in the buffer stack regardless).
///
/// Called from the dump-state builders (attached clients, per frame) and
/// from the main loop's 100ms housekeeping tick (detached sessions).
pub(crate) fn drain_osc52(app: &mut AppState) {
    if app.set_clipboard == "off" {
        return;
    }
    let Some((_sel, b64)) = take_pane_clipboard(app) else { return };
    let Ok(b64_str) = std::str::from_utf8(&b64) else { return };
    let Some(text) = crate::util::base64_decode(b64_str) else { return };
    // `on` lets the application create a buffer; `external` only forwards.
    // tmux's option says so in as many words, "whether to allow applications
    // to create paste buffers with an escape sequence ('on' only)", and
    // input_osc_52_parse returns before decoding unless the value is `on`
    // (input.c, the `!= 2` guard). The forward below is not gated on `on`:
    // see the doc comment for why psmux still forwards on `external`.
    if app.set_clipboard == "on" {
        app.paste_add(text.clone());
    }
    app.clipboard_osc52 = Some(text);
}

/// Drain on each activity tick, including hidden panes and detached sessions,
/// so a later window switch or attach cannot replay events emitted unseen.
/// Only enabled tmux passthrough bodies are queued, so with
/// `allow-passthrough off` this is one atomic load and locks no pane.
pub(crate) fn drain_host_events(app: &mut AppState) {
    if !vt100::host_events_pending() {
        if !app.host_events.host_events.is_empty()
            && !app.client_registry.values().any(|client| !client.is_control)
        {
            app.host_events = Default::default();
        }
        return;
    }
    fn pane(p: &crate::types::Pane, visible: bool, mode: &str, attached: bool, out: &mut crate::frame_oneshot::OneShots) {
        let term = p.live_term.as_ref().unwrap_or(&p.term);
        if let Ok(mut parser) = term.lock() {
            for event in parser.screen_mut().take_host_events() {
                // tmux writes a passthrough only for `on` (visible panes) and
                // `all` (any pane); nothing else reaches the host terminal.
                if attached && event.passthrough && (mode == "all" || (mode == "on" && visible)) {
                    out.host_raw |= event.passthrough;
                    out.push_host_event(event.bytes);
                }
            }
        }
    }
    fn walk(node: &Node, visible: bool, zoom: Option<usize>, mode: &str, attached: bool, out: &mut crate::frame_oneshot::OneShots) {
        match node {
            Node::Leaf(p) => pane(p, visible && zoom.map_or(true, |id| id == p.id), mode, attached, out),
            Node::Split { children, .. } => for child in children { walk(child, visible, zoom, mode, attached, out); },
        }
    }
    let attached = app.client_registry.values().any(|client| !client.is_control);
    let mut events = std::mem::take(&mut app.host_events);
    if !attached { events = Default::default(); }
    for (i, win) in app.windows.iter().enumerate() {
        let visible = i == app.active_idx;
        let zoom = if win.zoom_saved.is_some() { crate::tree::active_pane(&win.root, &win.active_path).map(|p| p.id) } else { None };
        walk(&win.root, visible, zoom, &app.allow_passthrough, attached, &mut events);
        for float in &win.floating {
            pane(&float.pane, visible, &app.allow_passthrough, attached, &mut events);
        }
    }
    if let crate::types::Mode::PopupMode { popup_pane: Some(p), .. } = &app.mode {
        pane(p, true, &app.allow_passthrough, attached, &mut events);
    }
    app.host_events = events;
}

/// The clipboard write and bell staged for the next frame, taken so they go
/// out once.
pub(crate) fn take_frame_oneshots(app: &mut AppState) -> crate::frame_oneshot::OneShots {
    drain_host_events(app);
    let host = std::mem::take(&mut app.host_events);
    crate::frame_oneshot::OneShots {
        host_events: host.host_events,
        host_raw: host.host_raw,
        clip_b64: app.clipboard_osc52.take().map(|t| crate::util::base64_encode(&t)),
        bell: std::mem::take(&mut app.bell_forward),
        // Last in the frame with the clipboard and bell, so a frame that
        // supersedes this one unread carries them on: the server sends each
        // blob once, and the builder's own text is followed by the render
        // options and overlay fields, where `take` cannot find them.
        image_blobs: {
            let json = crate::server::build_image_blobs_json(app);
            json[1..json.len() - 1].to_string()
        },
    }
}

/// Drain a pending OSC 52 clipboard payload from any pane in the tree.
/// Returns the first `(selector, base64_data)` found and clears it on the
/// source pane.  Lets a child process inside any pane (e.g. Claude Code's
/// `/copy`) ask the host terminal to copy text — the dump-state builder
/// stages the result onto `App.clipboard_osc52`, the client re-emits OSC
/// 52 on its own stdout, and the host terminal performs the copy.
pub(crate) fn take_pane_clipboard(app: &AppState) -> Option<(Vec<u8>, Vec<u8>)> {
    for win in &app.windows {
        if let Some(payload) = drain_clipboard_in_node(&win.root) {
            return Some(payload);
        }
    }
    None
}

fn drain_clipboard_in_node(node: &Node) -> Option<(Vec<u8>, Vec<u8>)> {
    match node {
        Node::Leaf(p) => {
            if p.dead {
                return None;
            }
            let mut parser = p.term.lock().ok()?;
            parser.screen_mut().take_clipboard()
        }
        Node::Split { children, .. } => {
            for c in children {
                if let Some(r) = drain_clipboard_in_node(c) {
                    return Some(r);
                }
            }
            None
        }
    }
}

fn propagate_osc_titles_in_tree(node: &mut Node, dirty: &mut bool) {
    match node {
        Node::Leaf(p) => {
            if p.dead || p.title_locked {
                return;
            }
            if let Ok(mut parser) = p.term.lock() {
                // CSI 23 ; 0 t restored a title saved before the program set
                // any: back to the pane's first title, the host name, as in
                // tmux (window.c:1479-1480 at tag 3.8). An empty title alone
                // still means "none set" and changes nothing.
                let reset = parser.screen_mut().take_title_reset();
                let osc = parser.screen().title();
                let title = if !osc.is_empty() {
                    Some(osc.to_string())
                } else if reset {
                    Some(crate::format::hostname_cached())
                } else {
                    None
                };
                drop(parser);
                if let Some(title) = title {
                    if p.title != title {
                        p.title = title;
                        *dirty = true;
                    }
                }
            }
        }
        Node::Split { children, .. } => {
            for c in children {
                propagate_osc_titles_in_tree(c, dirty);
            }
        }
    }
}

/// Walk a pane tree and check/consume bell_pending flags.
/// Returns true if any pane had a pending bell.
fn check_pane_bells(node: &Node) -> bool {
    match node {
        Node::Leaf(p) => p
            .bell_pending
            .swap(false, std::sync::atomic::Ordering::AcqRel),
        Node::Split { children, .. } => {
            let mut any = false;
            for c in children {
                if check_pane_bells(c) {
                    any = true;
                }
            }
            any
        }
    }
}

/// Injects ESC[row;colR into any pane whose reader thread detected ESC[6n.
/// pwsh re-issues the CPR query after lock/unlock; without this response it
/// blocks indefinitely since the preemptive write at spawn time is long gone.
pub(crate) fn drain_cpr_pending(node: &mut crate::types::Node) {
    use std::io::Write as _;
    match node {
        crate::types::Node::Leaf(p) => {
            if p.cpr_pending
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                let (r, c) = p
                    .term
                    .lock()
                    .map(|g| g.screen().cursor_position())
                    .unwrap_or((0, 0));
                let response = format!("\x1b[{};{}R", r + 1, c + 1);
                let _ = p.writer.write_all(response.as_bytes());
                let _ = p.writer.flush();
            }
        }
        crate::types::Node::Split { children, .. } => {
            for c in children {
                drain_cpr_pending(c);
            }
        }
    }
}

/// Issue #597: write any DA1/DA2/DSR/DECRQM answers this pane's parser thread
/// composed into the pane's PTY input.
///
/// The PTY writer, not `mouse_inject::send_vt_response`: at pane startup the
/// party waiting for the DA1 answer is the console host itself (OpenConsole
/// opens with `ESC[1t ESC[c` and parks the child's console connect until the
/// answer arrives on the input pipe), and a console input record would never
/// reach it.  It is the same path `drain_cpr_pending` above uses for ESC[6n,
/// which is measured working under both the inbox host and OpenConsole.
pub(crate) fn drain_device_replies(node: &mut crate::types::Node) {
    use std::io::Write as _;
    match node {
        crate::types::Node::Leaf(p) => {
            if let Some(bytes) = crate::types::take_device_replies(p.id) {
                let _ = p.writer.write_all(&bytes);
                let _ = p.writer.flush();
            }
        }
        crate::types::Node::Split { children, .. } => {
            for c in children {
                drain_device_replies(c);
            }
        }
    }
}

/// Issue #473: format an RGB triple as the xterm 16-bit-per-channel reply
/// payload (`rgb:RRRR/GGGG/BBBB`), scaling 8-bit values by duplication.
fn x11_rgb((r, g, b): (u8, u8, u8)) -> String {
    format!("rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}")
}

/// Issue #473: answer terminal color queries detected in a pane's output.
///
/// `bits` is the pane's drained `color_query_pending` bitmask.  Delivery is
/// split by sequence type because ConPTY treats them differently on the
/// child-input path (verified on Win11 26200, WT 1.24):
///   * CSI replies (`?997;Nn`) pass through a normal pipe write intact — the
///     same path the ESC[6n CPR responder uses.
///   * Complete OSC replies written to the pseudoconsole input pipe are
///     consumed by ConPTY before the child sees them, so they are injected
///     as console KEY_EVENT records via WriteConsoleInputW instead
///     (`send_vt_response`).
///
/// When injection fails on Windows the OSC reply is LOST, and since #597 the
/// code says so rather than writing it to the pipe anyway.  A reporter on
/// 19045 whose injection was failing saw the colour replies never arrive and
/// read the pipe write as a fallback that was also broken.  Measured on 26200
/// with the `PSMUX_FAKE_INJECT_FAIL` seam and again with a plain write to a
/// live pane's input pipe: a `PLAIN` payload and a CSI reply arrive byte for
/// byte, a complete OSC arrives as nothing at all, and a DCS arrives as a bare
/// `ESC` with its body eaten.  So the pipe was never a second channel for an
/// OSC on this platform, and for a DCS it is worse than none: a lone `ESC` is
/// an Escape keypress to whatever is reading the pane.  The pipe write is kept
/// only where it is the sole channel and is known to work: no child pid, and
/// non-Windows, where nothing filters the pipe.
///
/// ConPTY also consumes the OSC 10;?/11;? QUERIES on the output path, so they
/// normally never reach psmux.  Applications that need the full picture
/// (GitHub Copilot CLI) issue fg/bg/palette queries as one burst; when the
/// palette burst is observed (index 0 queried), the fg/bg replies they are
/// simultaneously waiting for are included as well.
pub(crate) fn answer_color_queries(
    bits: u32,
    writer: &mut dyn std::io::Write,
    child_pid: Option<u32>,
    colors: &crate::types::HostColors,
) {
    answer_color_queries_for_pane(bits, writer, child_pid, colors, None);
}

/// Issue #685: as [`answer_color_queries`], with the asking pane's own OSC 4
/// palette taking precedence over the host terminal's, the way tmux answers
/// from `wp->palette` first.
pub(crate) fn answer_color_queries_for_pane(
    bits: u32,
    writer: &mut dyn std::io::Write,
    child_pid: Option<u32>,
    colors: &crate::types::HostColors,
    pane_palette: Option<[Option<(u8, u8, u8)>; 16]>,
) {
    if bits == 0 { return; }
    let (scheme, osc) = build_color_replies_for_pane(bits, colors, pane_palette);
    if let Some(scheme) = scheme {
        let _ = writer.write_all(scheme.as_bytes());
        let _ = writer.flush();
    }
    if osc.is_empty() { return; }
    let mut delivered = false;
    if let Some(pid) = child_pid {
        delivered = crate::platform::mouse_inject::send_vt_reply(pid, &osc);
    }
    if delivered { return; }
    match osc_delivery_fallback(child_pid.is_some()) {
        OscFallback::Pipe => {
            let _ = writer.write_all(osc.as_bytes());
            let _ = writer.flush();
        }
        OscFallback::Lost => {
            crate::platform::mouse_inject::log_lost_reply(child_pid, "OSC colour", osc.len());
        }
    }
}

/// What to do with an OSC reply that console injection could not deliver.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum OscFallback {
    /// Write it to the pane's input pipe: the only channel there is, and one
    /// that carries an OSC everywhere except in front of a ConPTY.
    Pipe,
    /// Nothing left to try.  ConPTY consumes an OSC written to a pane's input
    /// pipe (measured), so writing it there would deliver nothing and can leak
    /// a stray control byte into the pane.  Say it was lost instead.
    Lost,
}

/// Issue #597: pick the fallback for an OSC reply injection could not deliver.
///
/// `had_pid` is false when psmux never learned the pane child's process id, in
/// which case injection was never attempted and the pipe is all there is.
pub(crate) fn osc_delivery_fallback(had_pid: bool) -> OscFallback {
    if cfg!(windows) && had_pid { OscFallback::Lost } else { OscFallback::Pipe }
}

/// Build the reply strings for a color-query bitmask: the CSI scheme reply
/// (`?997;Nn`, separate because it may be pipe-written) and the concatenated
/// OSC 10/11/4 replies, in query order.
pub(crate) fn build_color_replies(
    bits: u32,
    colors: &crate::types::HostColors,
) -> (Option<String>, String) {
    build_color_replies_for_pane(bits, colors, None)
}

/// Issue #685: the same reply, but answering palette queries from the asking
/// pane's OWN OSC 4 palette when it has an entry for that index.
///
/// tmux does exactly this: `input_osc_4` (`input.c:2947`) calls
/// `colour_palette_get` on the pane's palette and replies from it, and only
/// when the pane has no entry does it forward the question to the real
/// terminal (`input_add_request`, `INPUT_REQUEST_PALETTE`).  Without the
/// override a pane that had just set index 4 to `#000080` would be told the
/// outer terminal's `#0037DA`, which is the same mismatch #685 is about.
pub(crate) fn build_color_replies_for_pane(
    bits: u32,
    colors: &crate::types::HostColors,
    pane_palette: Option<[Option<(u8, u8, u8)>; 16]>,
) -> (Option<String>, String) {
    let scheme = if bits & crate::types::COLOR_QUERY_SCHEME != 0 {
        Some(scheme_reply(colors, None))
    } else {
        None
    };
    let mut osc = String::new();
    let burst = bits & 1 != 0; // palette index 0 queried → full-burst app
    // A bit does not say how its query ended, so these replies end in ST.
    if bits & crate::types::COLOR_QUERY_FG != 0 || burst {
        osc.push_str(&foreground_reply(colors, false).unwrap_or_default());
    }
    if bits & crate::types::COLOR_QUERY_BG != 0 || burst {
        osc.push_str(&background_reply(colors, false).unwrap_or_default());
    }
    for i in 0..16usize {
        if bits & (1u32 << i) != 0 {
            let own = pane_palette.and_then(|p| p[i]);
            osc.push_str(&palette_reply(i, colors, own, false).unwrap_or_default());
        }
    }
    (scheme, osc)
}

/// How a colour reply ends: the way its query did, BEL or ST, as tmux's
/// `input_osc_colour_reply` ends it with `ictx->input_end` (input.c at tag
/// 3.8).
fn osc_end(bel: bool) -> &'static str {
    if bel { "\x07" } else { "\x1b\\" }
}

/// The light or dark scheme reply to `CSI ? 996 n`: `CSI ? 997 ; 1 n` for a
/// dark pane, `CSI ? 997 ; 2 n` for a light one, decided as
/// crate::pane_theme::is_dark decides. `pane_background` is the pane's own
/// background when the query was met, `None` for one it has none of.
pub(crate) fn scheme_reply(
    colors: &crate::types::HostColors,
    pane_background: Option<(u8, u8, u8)>,
) -> String {
    crate::pane_theme::report(crate::pane_theme::is_dark(colors, pane_background)).to_string()
}

/// The `OSC 10` reply, when the outer terminal's foreground is known, ended
/// in BEL when `bel` (the query was) and in ST otherwise.
pub(crate) fn foreground_reply(colors: &crate::types::HostColors, bel: bool) -> Option<String> {
    colors.fg.map(|rgb| format!("\x1b]10;{}{}", x11_rgb(rgb), osc_end(bel)))
}

/// The `OSC 11` reply, when the outer terminal's background is known, ended
/// as [`foreground_reply`] is.
pub(crate) fn background_reply(colors: &crate::types::HostColors, bel: bool) -> Option<String> {
    colors.bg.map(|rgb| format!("\x1b]11;{}{}", x11_rgb(rgb), osc_end(bel)))
}

/// The reply to `OSC n ; ?` (10 or 11) with a colour of the pane's own,
/// ended as [`foreground_reply`] is.
pub(crate) fn pane_colour_reply(n: u8, rgb: (u8, u8, u8), bel: bool) -> String {
    format!("\x1b]{n};{}{}", x11_rgb(rgb), osc_end(bel))
}

/// The `OSC 4` reply for palette index `i`, ended as [`foreground_reply`] is.
/// The pane's own entry (`own`) wins, the outer terminal's is the fallback
/// (issue #685). The client reports only the sixteen ANSI colours of the
/// outer terminal, so an index of 16 or more with no entry is answered from
/// the xterm 256 colour table (#1018). tmux asks the outer terminal for it
/// (input_add_request, input.c:2955) and gives no reply when no client can be
/// asked or none answers in 500 ms; nearly every terminal answers with this
/// same table, and answering from it never holds the pane's later replies.
pub(crate) fn palette_reply(
    i: usize,
    colors: &crate::types::HostColors,
    own: Option<(u8, u8, u8)>,
    bel: bool,
) -> Option<String> {
    own.or_else(|| colors.palette.get(i).copied().flatten())
        .or_else(|| u8::try_from(i).ok().filter(|&n| n >= 16).map(vt100::xterm_rgb))
        .map(|rgb| format!("\x1b]4;{};{}{}", i, x11_rgb(rgb), osc_end(bel)))
}

/// Issue #473: walk a pane tree and answer any pending terminal color queries.
/// Mirrors `drain_cpr_pending`.
pub(crate) fn drain_color_queries(node: &mut crate::types::Node, colors: &crate::types::HostColors) {
    match node {
        crate::types::Node::Leaf(p) => {
            let bits = p.color_query_pending.swap(0, std::sync::atomic::Ordering::AcqRel);
            if bits != 0 {
                let own = crate::types::pane_palette(p.id);
                answer_color_queries_for_pane(bits, &mut *p.writer, p.child_pid, colors, own);
            }
        }
        crate::types::Node::Split { children, .. } => {
            for c in children {
                drain_color_queries(c, colors);
            }
        }
    }
}

/// The tmux-compatible command names and aliases, for validating a command
/// name (list-commands prints crate::list_commands::COMMAND_TABLE instead).
pub(crate) const TMUX_COMMANDS: &[&str] = &[
    "attach-session (attach)",
    "bind-key (bind)",
    "break-pane (breakp)",
    "capture-pane (capturep)",
    "choose-buffer (chooseb)",
    "choose-client",
    "choose-tree",
    "clear-history (clearhist)",
    "clear-prompt-history (clearphist)",
    "clock-mode",
    "command-prompt",
    "confirm-before (confirm)",
    "copy-mode",
    "customize-mode",
    "delete-buffer (deleteb)",
    "detach-client (detach)",
    "display-menu (menu)",
    "display-message (display)",
    "display-panes (displayp)",
    "display-popup (popup)",
    "find-window (findw)",
    "has-session (has)",
    "if-shell (if)",
    "join-pane (joinp)",
    "kill-pane (killp)",
    "kill-server",
    "kill-session",
    "kill-window (killw)",
    "last-pane (lastp)",
    "last-window (last)",
    "link-window (linkw)",
    "list-buffers (lsb)",
    "list-clients (lsc)",
    "list-commands (lscm)",
    "list-keys (lsk)",
    "list-panes (lsp)",
    "list-sessions (ls)",
    "list-windows (lsw)",
    "load-buffer (loadb)",
    "lock-client (lockc)",
    "lock-server (lock)",
    "lock-session (locks)",
    "move-pane (movep)",
    "move-window (movew)",
    "new-session (new)",
    "new-window (neww)",
    "next-layout (nextl)",
    "next-window (next)",
    "paste-buffer (pasteb)",
    "pipe-pane (pipep)",
    "previous-layout (prevl)",
    "previous-window (prev)",
    "refresh-client (refresh)",
    "rename-session (rename)",
    "rename-window (renamew)",
    "resize-pane (resizep)",
    "resize-window (resizew)",
    "respawn-pane (respawnp)",
    "respawn-window (respawnw)",
    "rotate-window (rotatew)",
    "run-shell (run)",
    "save-buffer (saveb)",
    "select-layout (selectl)",
    "select-pane (selectp)",
    "select-window (selectw)",
    "send-keys (send)",
    "send-prefix",
    "set-buffer (setb)",
    "set-environment (setenv)",
    "set-hook",
    "set-option (set)",
    "set-window-option (setw)",
    "show-buffer (showb)",
    "show-environment (showenv)",
    "show-hooks",
    "show-messages (showmsgs)",
    "show-options (show)",
    "show-prompt-history (showphist)",
    "show-window-options (showw)",
    "source-file (source)",
    "split-window (splitw)",
    "start-server (start)",
    "suspend-client (suspendc)",
    "swap-pane (swapp)",
    "swap-window (swapw)",
    "switch-client (switchc)",
    "unbind-key (unbind)",
    "unlink-window (unlinkw)",
    "wait-for (wait)",
];

#[cfg(test)]
#[path = "../../tests-rs/test_issue431_server_desc.rs"]
mod test_issue431_server_desc;

#[cfg(test)]
#[path = "../../tests-rs/test_sixel_erased_desc.rs"]
mod test_sixel_erased_desc;

#[cfg(test)]
#[path = "../../tests-rs/test_live_client_styles.rs"]
mod tests_live_client_styles;

#[cfg(test)]
#[path = "../../tests-rs/test_render_path_async_format.rs"]
mod tests_render_path_async_format;

#[cfg(test)]
#[path = "../../tests-rs/test_issue633_followup_render_fallback.rs"]
mod tests_issue633_followup_render_fallback;

#[cfg(test)]
#[path = "../../tests-rs/test_issue556_color_reply_order.rs"]
mod tests_issue556_color_reply_order;

#[cfg(test)]
#[path = "../../tests-rs/test_issue559_monitor_silence.rs"]
mod tests_issue559_monitor_silence;

#[cfg(test)]
#[path = "../../tests-rs/test_issue876_bell_status_refresh.rs"]
mod tests_issue876_bell_status_refresh;

#[cfg(test)]
#[path = "../../tests-rs/test_issue759_session_name_frame.rs"]
mod tests_issue759_session_name_frame;

#[cfg(test)]
#[path = "../../tests-rs/test_issue658_rename_walk_activity_gate.rs"]
mod tests_issue658_rename_walk_activity_gate;


/// What [`request_client_prompt`] did with a `command-prompt` request.
#[derive(Debug, PartialEq, Eq)]
pub enum PromptRequestOutcome {
    /// The request is queued for a client under this id.
    Queued(u64),
    /// That client already has a prompt request open, so this one is dropped,
    /// as tmux drops a prompt for a client that has one (`tc->prompt_string
    /// != NULL`, cmd-command-prompt.c:100).
    Ignored,
}

/// The client a prompt opens on when `-t` names none: the most recently
/// active attached client that can draw one (tmux's best client,
/// cmd-find.c `cmd_find_best_client`). Control mode clients have no screen.
pub fn best_prompt_client(app: &AppState) -> Option<u64> {
    app.client_registry
        .values()
        .filter(|ci| !ci.is_control)
        .max_by_key(|ci| (ci.last_activity, ci.id))
        .map(|ci| ci.id)
}

/// `confirm-before` from the command line or another connection: open the
/// prompt the attached client draws.
///
/// Deviation from tmux, kept on purpose: with no client attached tmux refuses
/// (CMD_CLIENT_TFLAG resolves the target client first, cmd-queue.c:604, and
/// fails with `no current client`, cmd-find.c:1298). psmux opens the prompt
/// anyway, because scripts and test harnesses drive detached sessions this
/// way: they open it, read `confirm_active` from dump-state, and answer it
/// with send-keys or confirm-respond. Such a prompt is dropped when the first
/// client attaches (see `AppState::register_client_with_pid`), so it never
/// greets a client that did not ask for it.
///
/// The `Result` is kept for the reply the command line prints.
pub fn open_confirm_prompt(
    app: &mut AppState,
    spec: &crate::confirm::ConfirmSpec,
    command: String,
) -> Result<(), String> {
    // tmux shows `-p` as given, formats expanded (status_prompt_set), and
    // otherwise `Confirm '<command>'? (y/n)`. A newer prompt replaces the one
    // showing, as status_prompt_set clears the old one.
    let prompt = match &spec.prompt {
        Some(p) => crate::format::expand_format(p, app),
        None => crate::confirm::prompt_text(spec, &command),
    };
    app.mode = crate::types::Mode::ConfirmMode {
        prompt,
        command,
        input: String::new(),
        key: spec.key,
        default_yes: spec.default_yes,
    };
    Ok(())
}

/// `command-prompt <args>` run anywhere but a client's own key binding: from
/// the command line, a hook, or a binding the server runs. The prompt opens on
/// an attached client (tmux status_prompt_set on the target client), which
/// receives it in its state frame as `prompt_request` and opens it with the
/// same parse and the same editor a prefix binding's prompt has (#789 follow
/// up). Before this, the command line kept only `-I` and opened a prompt in
/// the server that no client drew.
///
/// `args` is everything after `command-prompt`. Formats in `-I` and in the
/// labels are expanded here, where the session's values are; the template is
/// expanded only with `-F`, as tmux does.
pub fn request_client_prompt(app: &mut AppState, args: &str) -> Result<PromptRequestOutcome, String> {
    let spec = crate::client::parse_command_prompt_args(args);
    // tmux's prompt types (status.c:52); anything else is refused
    // (cmd-command-prompt.c:151).
    if let Some(t) = spec.prompt_type.as_deref() {
        if !matches!(t, "command" | "search" | "target" | "window-target") {
            return Err(format!("unknown type: {}", t));
        }
    }
    let client_id = match spec.target.as_deref() {
        Some(t) => {
            // `%N` is tmux shorthand for the client on /dev/pts/N.
            let wanted = match t.strip_prefix('%') {
                Some(n) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => format!("/dev/pts/{}", n),
                _ => t.to_string(),
            };
            match crate::format::find_client_by_name(app, &wanted) {
                Some(id) => id,
                // Anything that is not a client name named this server's
                // session: the command line routed here by it already.
                None if !wanted.starts_with('/') => {
                    best_prompt_client(app).ok_or_else(|| "no current client".to_string())?
                }
                None => return Err(format!("can't find client: {}", t)),
            }
        }
        None => best_prompt_client(app).ok_or_else(|| "no current client".to_string())?,
    };
    if app.prompt_request.as_ref().is_some_and(|r| r.client_id == client_id) {
        return Ok(PromptRequestOutcome::Ignored);
    }
    let expand = |s: &str| if s.contains('#') { crate::format::expand_format(s, app) } else { s.to_string() };
    let prompts: Vec<(Option<String>, String)> = spec
        .prompts()
        .into_iter()
        .map(|(label, initial)| (label.map(|l| expand(&l)), expand(&initial)))
        .collect();
    // Untimed: `%%` is the placeholder here, and a strftime pass would turn
    // it into `%` before any answer is put in (tmux keeps it: `-F
    // '#{session_name}-%%'` answered q gives `<session>-q`).
    let template = if spec.format {
        spec.template.as_deref().map(|t| crate::format::expand_format_untimed(t, app))
    } else {
        spec.template.clone()
    };
    let pid = app.client_registry.get(&client_id).map_or(0, |ci| ci.pid);
    app.prompt_request_seq += 1;
    let id = app.prompt_request_seq;
    // The same precedence the copy mode prompt and tmux use: -1 over -N over
    // -k (cmd-command-prompt.c:157 to :166).
    let single = spec.single;
    let numeric = !single && spec.numeric;
    let key = !single && !numeric && spec.key;
    app.prompt_request = Some(crate::types::PromptRequest {
        id,
        pid,
        client_id,
        prompts,
        template,
        key,
        single,
        numeric,
        search: spec.search,
        complete: spec.completes(),
    });
    Ok(PromptRequestOutcome::Queued(id))
}

#[cfg(test)]
#[path = "../../tests-rs/test_cli_command_prompt_client.rs"]
mod test_cli_command_prompt_client;

#[cfg(test)]
#[path = "../../tests-rs/test_stale_confirm.rs"]
mod test_stale_confirm;

#[cfg(test)]
#[path = "../../tests-rs/test_disc694_other_end_frame.rs"]
mod test_disc694_other_end_frame;

#[cfg(test)]
#[path = "../../tests-rs/test_issue1162_window_rename.rs"]
mod test_issue1162_window_rename;
