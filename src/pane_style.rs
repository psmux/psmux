//! Pane scope for tmux's window and pane drawing options (#1175).
//!
//! tmux gives `window-style`, `window-active-style`, `pane-border-style`,
//! `pane-active-border-style`, `pane-border-format`, `pane-border-lines` and
//! `pane-border-status` the scope `OPTIONS_TABLE_WINDOW|OPTIONS_TABLE_PANE`
//! (options-table.c), so `set-option -p -t %N` puts a value on one pane and
//! the pane draws with it: `tty_style_changed` (tty.c) reads the two content
//! styles from `wp->options`, and window-border.c reads the border style and
//! the border format from `wp->options` too. Each lookup walks pane, window,
//! global, so a pane's own value wins over its window's, which wins over the
//! global one.
//!
//! `pane-border-lines` and `pane-border-status` are stored and shown per pane
//! as tmux stores them, and as tmux they do not change how a TILED pane is
//! drawn: tmux reads both from the window for a tiled pane
//! (`window_pane_get_pane_lines`, `window_pane_get_pane_status`, window.c),
//! the pane value only matters for a floating pane there.
//!
//! The Claude Code teammate backend sets the first four on every teammate
//! pane; psmux refused all of them, so teammate panes lost their colours and
//! their labels.
//!
//! Cost when nothing is set per pane or per window: the frame writer checks
//! one flag ([`AppState::pane_style_local`]) and appends nothing.

use crate::types::{AppState, Node, Pane, Window};

/// tmux's window and pane drawing options that psmux takes with `-p`.
pub(crate) const OPTIONS: &[&str] = &[
    "window-style",
    "window-active-style",
    "pane-border-style",
    "pane-active-border-style",
    "pane-border-format",
    "pane-border-lines",
    "pane-border-status",
];

/// The style options among [`OPTIONS`]: tmux appends to a style with a comma
/// (options.c `options_from_string`, `"%s,%s"`).
const STYLES: &[&str] = &[
    "window-style",
    "window-active-style",
    "pane-border-style",
    "pane-active-border-style",
];

/// The options whose pane or window value changes how a tiled pane is drawn.
const DRAWN: &[&str] = &[
    "window-style",
    "window-active-style",
    "pane-border-style",
    "pane-active-border-style",
    "pane-border-format",
];

pub(crate) fn is_name(name: &str) -> bool {
    OPTIONS.contains(&name)
}

/// True when a pane or window value of `name` changes what is drawn.
pub(crate) fn is_drawn(name: &str) -> bool {
    DRAWN.contains(&name)
}

/// tmux refuses a choice it does not know (`unknown value: bogus`).
pub(crate) fn validate(name: &str, value: &str) -> Result<(), String> {
    match name {
        "pane-border-lines" if !crate::border_lines::is_valid(value) => {
            Err(format!("unknown value: {}", value))
        }
        "pane-border-status" if !matches!(value, "off" | "top" | "bottom") => {
            Err(format!("unknown value: {}", value))
        }
        _ => Ok(()),
    }
}

/// What `-a` leaves on a pane's own value: a style gets `own,value`, any other
/// string `ownvalue`; with no own value it is `value` alone (tmux reads the
/// pane's own entry with `options_get_only`).
pub(crate) fn appended(name: &str, own: Option<&str>, value: &str) -> String {
    match own {
        Some(own) if STYLES.contains(&name) && !own.is_empty() => format!("{},{}", own, value),
        Some(own) => format!("{}{}", own, value),
        None => value.to_string(),
    }
}

/// A pane's own value of `name`, else its window's. None means the global
/// value, which the frame already carries.
pub(crate) fn own_or_window<'a>(window: &'a Window, pane: &'a Pane, name: &str) -> Option<&'a str> {
    pane.pane_options
        .get(name)
        .or_else(|| window.window_options.get(name))
        .map(String::as_str)
}

/// Note that a pane or window now holds one of the drawn options, so the
/// frame writer and the colour pass start looking. Never cleared: a stale
/// `true` costs one walk of the active window per frame, nothing more.
pub(crate) fn note_set(app: &mut AppState, name: &str) {
    if is_drawn(name) {
        app.pane_style_local = true;
    }
}

/// `pane-border-format` for one pane: its own, its window's, else `global`.
pub(crate) fn border_format<'a>(window: &'a Window, pane: &'a Pane, global: &'a str) -> &'a str {
    own_or_window(window, pane, "pane-border-format").unwrap_or(global)
}

/// The content styles one pane has of its own or from its window:
/// (`window-style`, `window-active-style`), expanded for the pane, or None
/// when it uses the global pair.
pub(crate) fn content_styles(
    app: &AppState,
    window: &Window,
    pane: &Pane,
) -> Option<(Option<String>, Option<String>)> {
    let style = own_or_window(window, pane, "window-style");
    let active = own_or_window(window, pane, "window-active-style");
    if style.is_none() && active.is_none() {
        return None;
    }
    let expand = |v: &str| crate::format::expand_format_for_pane_by_id(v, app, pane.id);
    Some((style.map(expand), active.map(expand)))
}

/// `set-option -p [-u|-a|-o] [-q] -t pane <name> [value]` for one of
/// [`OPTIONS`], with the reply the caller prints (empty on success).
///
/// As tmux: `-u` removes the pane's own entry (an absent one is no error),
/// `-a` appends to the pane's own value only, `-o` on a name the pane owns is
/// `already set: <name>` (silent under `-q`), and a choice tmux does not
/// know is refused.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_set(
    app: &mut AppState,
    target: &str,
    option: &str,
    value: &str,
    unset: bool,
    append: bool,
    only_if_unset: bool,
    quiet: bool,
) -> String {
    let Some(pane) = crate::server::options::resolve_option_target_pane(app, target) else {
        return format!("ERROR: can't find pane: {}", target);
    };
    let store = &mut pane.pane_options;
    if unset {
        store.remove(option);
        return String::new();
    }
    if only_if_unset && store.contains_key(option) {
        return if quiet { String::new() } else { format!("ERROR: already set: {}", option) };
    }
    let stored = if append {
        appended(option, store.get(option).map(String::as_str), value)
    } else {
        value.to_string()
    };
    if let Err(error) = validate(option, &stored) {
        return format!("ERROR: {}", error);
    }
    store.insert(option.to_string(), stored);
    note_set(app, option);
    String::new()
}

/// `select-pane -P style`: tmux sets the pane's `window-style` AND its
/// `window-active-style` to the style (cmd-select-pane.c:206-211).
pub(crate) fn select_pane_style(pane: &mut Pane, style: &str) {
    pane.pane_options.insert("window-style".to_string(), style.to_string());
    pane.pane_options.insert("window-active-style".to_string(), style.to_string());
    pane.pane_style = Some(style.to_string());
}

/// A window's `name`: its own `set -w` value, else the global one. For the
/// window level readers (label row, border lines, the frame), #1175.
pub(crate) fn window_value<'a>(app: &'a AppState, window: Option<&'a Window>, name: &str) -> Option<&'a str> {
    window
        .and_then(|w| w.window_options.get(name))
        .or_else(|| app.builtin_text_options.get(name))
        .map(String::as_str)
}

/// [`window_value`] for the window the client shows.
pub(crate) fn active_window_value<'a>(app: &'a AppState, name: &str) -> Option<&'a str> {
    window_value(app, app.windows.get(app.active_idx), name)
}

/// Append the shown window's `pane_border_status` (with its
/// `pane_border_format`) and `pane_border_lines` to a frame, each the
/// window's own value or the global one. One copy for the three frame
/// writers.
pub(crate) fn append_border_frame_json(app: &AppState, buf: &mut String) {
    use crate::server::helpers::json_escape_string;
    if let Some(pbs) = active_window_value(app, "pane-border-status") {
        if buf.ends_with('}') {
            buf.pop();
            buf.push_str(",\"pane_border_status\":\"");
            buf.push_str(&json_escape_string(pbs));
            buf.push('"');
            if let Some(pbf) = active_window_value(app, "pane-border-format") {
                buf.push_str(",\"pane_border_format\":\"");
                buf.push_str(&json_escape_string(pbf));
                buf.push('"');
            }
            buf.push('}');
        }
    }
    // pane-border-lines may be set without pane-border-status.
    if let Some(pbl) = active_window_value(app, "pane-border-lines") {
        if buf.ends_with('}') {
            buf.pop();
            buf.push_str(",\"pane_border_lines\":\"");
            buf.push_str(&json_escape_string(pbl));
            buf.push('"');
            buf.push('}');
        }
    }
}

fn json_field(buf: &mut String, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        buf.push_str(",\"");
        buf.push_str(key);
        buf.push_str("\":\"");
        buf.push_str(&crate::server::helpers::json_escape_string(value));
        buf.push('"');
    }
}

/// Append `"pane_looks":[{"id":N,"s":..,"as":..,"b":..,"ab":..},...]` to a
/// frame for every tiled pane of the active window that has a content or
/// border style of its own or from its window, each expanded for its pane.
/// Appends nothing when none has (the usual case).
pub(crate) fn append_frame_json(app: &AppState, buf: &mut String) {
    if !app.pane_style_local || !buf.ends_with('}') {
        return;
    }
    let Some(window) = app.windows.get(app.active_idx) else { return };
    // Every frame expands these, as it does the border labels (layout.rs) and
    // the status line: the render path, so `#{pane_current_command}` and
    // `#{pane_current_path}` read the process table the background refresh
    // keeps and never walk inline, and a `#()` job runs in the background.
    let _async_fmt = crate::format::AsyncFormatGuard::new();
    let mut out = String::new();
    let mut visit = |pane: &Pane| {
        let get = |name| own_or_window(window, pane, name);
        let (s, a, b, ab) = (
            get("window-style"),
            get("window-active-style"),
            get("pane-border-style"),
            get("pane-active-border-style"),
        );
        if s.is_none() && a.is_none() && b.is_none() && ab.is_none() {
            return;
        }
        let expand = |v: Option<&str>| v.map(|v| crate::format::expand_format_for_pane_by_id(v, app, pane.id));
        out.push_str(if out.is_empty() { "[" } else { "," });
        out.push_str(&format!("{{\"id\":{}", pane.id));
        json_field(&mut out, "s", expand(s).as_deref());
        json_field(&mut out, "as", expand(a).as_deref());
        json_field(&mut out, "b", expand(b).as_deref());
        json_field(&mut out, "ab", expand(ab).as_deref());
        out.push('}');
    };
    each_pane(&window.root, &mut visit);
    if out.is_empty() {
        return;
    }
    out.push(']');
    buf.pop();
    buf.push_str(",\"pane_looks\":");
    buf.push_str(&out);
    buf.push('}');
}

/// Visit every tiled pane under `node`, in layout order.
pub(crate) fn each_pane<'a>(node: &'a Node, visit: &mut impl FnMut(&'a Pane)) {
    match node {
        Node::Leaf(pane) => visit(pane),
        Node::Split { children, .. } => {
            for child in children {
                each_pane(child, visit);
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_issue1175_pane_style.rs"]
mod tests;
