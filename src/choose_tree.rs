//! The choose-tree (prefix+w) list model, ported from tmux so that the rows a
//! user sees, the keys those rows answer to and the default collapse state all
//! match tmux instead of merely resembling it (issue #625).
//!
//! Three tmux functions are mirrored here:
//!
//! * `window_tree_build_window` (window-tree.c) decides the default expansion.
//!   `prefix+w` runs `choose-tree -Zw`, which sets `data->type` to
//!   `WINDOW_TREE_WINDOW`, and the builder reads:
//!
//!   ```text
//!   if (data->type == WINDOW_TREE_SESSION ||
//!       data->type == WINDOW_TREE_WINDOW)
//!           expanded = 0;
//!   else
//!           expanded = 1;
//!   ```
//!
//!   so every window row starts COLLAPSED and its panes are hidden.
//!   `window_tree_build_session` only collapses for `WINDOW_TREE_SESSION`, so
//!   under `-w` the session rows stay expanded and the windows are listed.
//!
//! * `mode_tree_build_lines` (mode-tree.c) walks the tree and emits a line for
//!   each item, recursing into children ONLY while the parent is expanded:
//!
//!   ```text
//!   mti->line = (mtd->line_size - 1);
//!   if (mti->expanded)
//!           mode_tree_build_lines(mtd, &mti->children, depth + 1);
//!   ```
//!
//!   then stamps the jump key on each visible line:
//!
//!   ```text
//!   } else if (mti->line < 10)
//!           mti->key = '0' + mti->line;
//!   else if (mti->line < 36)
//!           mti->key = KEYC_META|('a' + mti->line - 10);
//!   else
//!           mti->key = KEYC_NONE;
//!   ```
//!
//!   The key is therefore a ZERO based index over the VISIBLE lines, not the
//!   window number and not a one based row number.
//!
//! * `mode_tree_key` (mode-tree.c) consumes that key with no confirmation
//!   step at all:
//!
//!   ```text
//!   choice = -1;
//!   for (i = 0; i < mtd->line_size; i++) {
//!           if (*key == mtd->line_list[i].item->key) {
//!                   choice = i;
//!                   break;
//!           }
//!   }
//!   if (choice != -1) {
//!           ...
//!           mtd->current = choice;
//!           *key = '\r';
//!           return (0);
//!   }
//!   ```
//!
//!   The digit moves the cursor AND is rewritten to Enter, so
//!   `window_tree_key` runs its `'\r'` arm on the very same keystroke: the
//!   target is activated and the chooser closes. No Enter is typed by the
//!   user, and there is no multi digit accumulator to get stuck in.

use std::collections::HashSet;

use crossterm::event::{KeyCode, KeyModifiers};

/// What a row in the flat chooser list represents. psmux stores rows as
/// `(is_win, win_id, pane_id, label, session)`, where a session header is
/// `is_win == true` with `win_id == usize::MAX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Session,
    Window,
    Pane,
}

/// Classify one psmux chooser row.
pub fn row_kind(is_win: bool, win_id: usize) -> RowKind {
    if !is_win {
        RowKind::Pane
    } else if win_id == usize::MAX {
        RowKind::Session
    } else {
        RowKind::Window
    }
}

/// The depth of a row, matching the `depth` argument `mode_tree_build_lines`
/// recurses with: sessions 0, windows 1, panes 2.
pub fn depth(kind: RowKind) -> usize {
    match kind {
        RowKind::Session => 0,
        RowKind::Window => 1,
        RowKind::Pane => 2,
    }
}

/// The index of a row's parent. Rows are emitted in tree order (a session,
/// then each of its windows, then each window's panes), so the parent is the
/// nearest preceding row one level shallower.
pub fn parent_of(kinds: &[RowKind], idx: usize) -> Option<usize> {
    let want = depth(*kinds.get(idx)?).checked_sub(1)?;
    (0..idx).rev().find(|&i| depth(kinds[i]) == want)
}

/// Which of the two client choosers a choose-tree command opens: the tree
/// prefix+w opens, or the session list prefix+s opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChooserKind {
    Tree,
    Session,
}

impl ChooserKind {
    /// The directive the server sends to open this chooser on a client.
    pub fn directive(self) -> &'static str {
        match self {
            ChooserKind::Tree => "CHOOSE-TREE",
            ChooserKind::Session => "CHOOSE-SESSION",
        }
    }

    /// The chooser a directive line names, if it names one.
    pub fn from_directive(line: &str) -> Option<ChooserKind> {
        parse_directive(line).map(|(kind, _)| kind)
    }
}

/// The line that opens `kind` on a client, carrying the choose-tree template
/// when there is one. The template goes as a JSON string after a space, so a
/// newline or any quote in it cannot end the line or be misread.
pub fn directive_line(kind: ChooserKind, template: Option<&str>) -> String {
    directive_line_with_format(kind, template, None)
}

/// The choose-tree options a directive carries when `-F` is given (#1160):
/// a JSON object after the directive word, `{"template":..,"format":..}`.
#[derive(serde::Serialize, serde::Deserialize)]
struct DirectiveOpts {
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    format: Option<String>,
    /// Plain `choose-tree` (no -s, no -w): every window opens expanded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    expand: bool,
    /// find-window: only the panes it matches are shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    find: Option<crate::find_window::FindWindow>,
}

/// The line that opens the tree find-window opens: every window expanded, as
/// tmux's WINDOW_TREE_PANE tree, and filtered to the panes `find` matches. A
/// client that predates the filter opens the whole tree.
pub fn find_directive_line(find: &crate::find_window::FindWindow) -> String {
    let opts = DirectiveOpts { template: None, format: None, expand: true, find: Some(find.clone()) };
    format!(
        "{} {}",
        ChooserKind::Tree.directive(),
        serde_json::to_string(&opts).unwrap_or_else(|_| "{}".to_string())
    )
}

/// The find-window a directive line carries, the reverse of
/// [`find_directive_line`].
pub fn directive_find(line: &str) -> Option<crate::find_window::FindWindow> {
    let json = line.strip_prefix(ChooserKind::Tree.directive())?.strip_prefix(' ')?;
    serde_json::from_str::<DirectiveOpts>(json).ok()?.find
}

/// [`directive_line`] carrying the `-F` row format too. Without a format the
/// line is the one [`directive_line`] has always written.
pub fn directive_line_with_format(kind: ChooserKind, template: Option<&str>, format: Option<&str>) -> String {
    directive_line_opts(kind, template, format, false)
}

/// [`directive_line_with_format`] carrying whether the windows open expanded
/// (see [`chooser_expands_windows`]). Without a format and without `expand`
/// the line is the one [`directive_line`] has always written.
pub fn directive_line_opts(kind: ChooserKind, template: Option<&str>, format: Option<&str>, expand: bool) -> String {
    if format.is_some() || expand {
        let opts = DirectiveOpts {
            template: template.map(str::to_string),
            format: format.map(str::to_string),
            expand,
            find: None,
        };
        return format!(
            "{} {}",
            kind.directive(),
            serde_json::to_string(&opts).unwrap_or_else(|_| "{}".to_string())
        );
    }
    match template {
        Some(t) => format!(
            "{} {}",
            kind.directive(),
            serde_json::to_string(t).unwrap_or_else(|_| "\"\"".to_string())
        ),
        None => kind.directive().to_string(),
    }
}

/// The chooser and template a directive line carries, the reverse of
/// [`directive_line`].
pub fn parse_directive(line: &str) -> Option<(ChooserKind, Option<String>)> {
    parse_directive_full(line).map(|(kind, template, _)| (kind, template))
}

/// The chooser, template and `-F` row format a directive line carries, the
/// reverse of [`directive_line_with_format`].
pub fn parse_directive_full(line: &str) -> Option<(ChooserKind, Option<String>, Option<String>)> {
    parse_directive_opts(line).map(|(kind, template, format, _)| (kind, template, format))
}

/// The chooser, template, `-F` row format and window expansion a directive
/// line carries, the reverse of [`directive_line_opts`].
pub fn parse_directive_opts(line: &str) -> Option<(ChooserKind, Option<String>, Option<String>, bool)> {
    let (head, rest) = match line.split_once(' ') {
        Some((h, r)) => (h, Some(r)),
        None => (line, None),
    };
    let kind = match head {
        "CHOOSE-TREE" => ChooserKind::Tree,
        "CHOOSE-SESSION" => ChooserKind::Session,
        _ => return None,
    };
    match rest {
        None => Some((kind, None, None, false)),
        Some(json) if json.starts_with('{') => serde_json::from_str::<DirectiveOpts>(json)
            .ok()
            .map(|o| (kind, o.template, o.format, o.expand)),
        Some(json) => serde_json::from_str::<String>(json).ok().map(|t| (kind, Some(t), None, false)),
    }
}

/// The `-F` row format of `choose-tree [flags] [template]`, the value tmux's
/// window_tree_init keeps as `data->format` (`args_get(args, 'F')`, the
/// last `-F` given), or `None` for WINDOW_TREE_DEFAULT_FORMAT.
pub fn chooser_format<S: AsRef<str>>(args: &[S]) -> Option<String> {
    let flags = crate::cli::expand_flag_clusters("choose-tree", args);
    let mut found = None;
    let mut i = 0;
    while i < flags.len() {
        let f = flags[i].as_str();
        if f == "--" {
            break;
        }
        let mut chars = f.chars();
        if chars.next() != Some('-') {
            break;
        }
        let Some(c) = chars.next() else { break };
        if chars.next().is_some() {
            break;
        }
        if crate::cli::flag_takes_value("choose-tree", c) {
            if c == 'F' {
                found = flags.get(i + 1).cloned();
            }
            i += 1;
        }
        i += 1;
    }
    found
}

/// The template argument of `choose-tree [flags] [template]` (and of the
/// choose-window and choose-session aliases), as tmux's window_tree_init
/// reads it: `args_string(args, 0)`, the first word after the flags, or
/// `None` when there is none and the chooser keeps its own action
/// (`WINDOW_TREE_DEFAULT_COMMAND`, `switch-client -Zt '%%'`). An empty
/// template is kept: tmux then runs nothing on Enter.
pub fn chooser_template<S: AsRef<str>>(args: &[S]) -> Option<String> {
    let flags = crate::cli::expand_flag_clusters("choose-tree", args);
    let mut i = 0;
    while i < flags.len() {
        let f = flags[i].as_str();
        if f == "--" {
            i += 1;
            break;
        }
        let mut chars = f.chars();
        if chars.next() != Some('-') {
            break;
        }
        let Some(c) = chars.next() else { break };
        if chars.next().is_some() {
            break;
        }
        if crate::cli::flag_takes_value("choose-tree", c) {
            i += 1;
        }
        i += 1;
    }
    flags.get(i).cloned()
}

/// tmux window_tree_get_target for a session row: `=name:`.
pub fn session_row_target(session: &str) -> String {
    format!("={}:", session)
}

/// tmux window_tree_get_target for a window row: `=name:index.`.
pub fn window_row_target(session: &str, index: usize) -> String {
    format!("={}:{}.", session, index)
}

/// tmux window_tree_get_target for a pane row: `=name:index.%id`.
pub fn pane_row_target(session: &str, index: usize, pane_id: usize) -> String {
    format!("={}:{}.%{}", session, index, pane_id)
}

/// The command a choose-tree template runs for a row, tmux's
/// mode_tree_run_command: `cmd_template_replace(template, target, 1)`, so the
/// first `%%` and every `%1` become the row's target. tmux escapes a `'` in
/// the target for `%%` (cmd.c, `quote == SQ`), so a session called `it's`
/// still fits in `'%%'`; [`crate::copy_prompt::template_replace`] does the
/// same inside single quotes, in the spelling psmux's parser reads.
pub fn template_command(template: &str, target: &str) -> String {
    crate::copy_prompt::template_replace(template, target, 1)
}

/// The chooser `name args...` opens. tmux's window_tree_init (window-tree.c)
/// lets `-s` win over `-w`:
///
/// ```text
/// if (args_has(args, 's'))
///         data->type = WINDOW_TREE_SESSION;
/// else if (args_has(args, 'w'))
///         data->type = WINDOW_TREE_WINDOW;
/// ```
///
/// `args` are choose-tree's own. choose-window and choose-session reach it
/// through tmux's default command aliases (`choose-tree -w`, `choose-tree -s`),
/// which append the caller's words, so `choose-window -s` is
/// `choose-tree -w -s` and opens the sessions. The flags are split as
/// `args_parse` splits them, so `-Zs` and `-sZ` both carry `-s` and the value
/// of `-F '#{s}'` is not read as a flag.
pub fn chooser_kind<S: AsRef<str>>(args: &[S]) -> ChooserKind {
    let flags = crate::cli::expand_flag_clusters("choose-tree", args);
    let mut i = 0;
    while i < flags.len() {
        let f = flags[i].as_str();
        if f == "--" {
            break;
        }
        let mut chars = f.chars();
        if chars.next() != Some('-') {
            break;
        }
        let Some(c) = chars.next() else { break };
        if chars.next().is_some() {
            break;
        }
        if c == 's' {
            return ChooserKind::Session;
        }
        if crate::cli::flag_takes_value("choose-tree", c) {
            i += 1;
        }
        i += 1;
    }
    ChooserKind::Tree
}

/// Whether `choose-tree [flags]` opens with every window expanded. tmux
/// window_tree_init makes a choose-tree without -s or -w a WINDOW_TREE_PANE
/// tree, and window_tree_build_window adds a window row expanded unless the
/// type is SESSION or WINDOW. So plain `choose-tree` shows every pane at once,
/// while prefix w (`choose-tree -Zw`) opens with the windows collapsed.
pub fn chooser_expands_windows<S: AsRef<str>>(args: &[S]) -> bool {
    let flags = crate::cli::expand_flag_clusters("choose-tree", args);
    let mut i = 0;
    while i < flags.len() {
        let f = flags[i].as_str();
        if f == "--" {
            break;
        }
        let mut chars = f.chars();
        if chars.next() != Some('-') {
            break;
        }
        let Some(c) = chars.next() else { break };
        if chars.next().is_some() {
            break;
        }
        if c == 's' || c == 'w' {
            return false;
        }
        if crate::cli::flag_takes_value("choose-tree", c) {
            i += 1;
        }
        i += 1;
    }
    true
}

/// tmux mode_tree_draw with mode_tree_align (tmux 3.6, window-tree.c aligns
/// window and pane items, not sessions): the name of a window or pane row is
/// right aligned to the widest name of its depth among the visible lines, so
/// " 0: pwsh" lines up with "10: pwsh". `rows` are the visible lines with
/// their kind; a label is `depth*2 spaces` + name + `: ` + text, as
/// client::tree_row_label builds it. A label whose name is not a number (an
/// older server's bare pane title) is left as it is.
pub fn align_row_labels(rows: &[(RowKind, &str)]) -> Vec<String> {
    fn split(kind: RowKind, label: &str) -> Option<(usize, &str, &str)> {
        if kind == RowKind::Session {
            return None;
        }
        let indent = label.len() - label.trim_start_matches(' ').len();
        let rest = &label[indent..];
        let end = rest.find(':')?;
        let name = &rest[..end];
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some((indent, name, &rest[end..]))
    }
    let mut widest: [usize; 3] = [0; 3];
    for &(kind, label) in rows {
        if let Some((_, name, _)) = split(kind, label) {
            let d = depth(kind);
            widest[d] = widest[d].max(name.len());
        }
    }
    rows.iter()
        .map(|&(kind, label)| match split(kind, label) {
            Some((indent, name, rest)) => format!(
                "{}{:>w$}{}",
                &label[..indent],
                name,
                rest,
                w = widest[depth(kind)]
            ),
            None => label.to_string(),
        })
        .collect()
}

/// tmux `window_tree_build_window` under `choose-tree -w`: every window row
/// starts collapsed, so panes are hidden until the user expands the window.
/// Session rows stay expanded, which is what makes the visible line numbers
/// line up with the window numbers in the status bar.
pub fn default_collapsed(kinds: &[RowKind]) -> HashSet<usize> {
    kinds
        .iter()
        .enumerate()
        .filter(|(_, k)| **k == RowKind::Window)
        .map(|(i, _)| i)
        .collect()
}

/// tmux `mode_tree_build_lines`: the visible lines, in order, as indices into
/// the full row list. A row is visible only while every ancestor is expanded.
pub fn visible_lines(kinds: &[RowKind], collapsed: &HashSet<usize>) -> Vec<usize> {
    let mut out = Vec::with_capacity(kinds.len());
    // The deepest level currently being skipped; rows at or below it are
    // children of a collapsed ancestor.
    let mut hide_below: Option<usize> = None;
    for (i, kind) in kinds.iter().enumerate() {
        let d = depth(*kind);
        if let Some(limit) = hide_below {
            if d > limit {
                continue;
            }
            hide_below = None;
        }
        out.push(i);
        if collapsed.contains(&i) {
            hide_below = Some(d);
        }
    }
    out
}

/// Whether the tree has no expandable rows at all. tmux tracks this per line
/// as `line->flat` and uses it to make Left/Right fall back to plain cursor
/// movement.
pub fn is_flat(kinds: &[RowKind]) -> bool {
    !kinds.iter().any(|k| depth(*k) > 0)
}

/// The jump key tmux stamps on a visible line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKey {
    /// `'0' + line` for lines 0..9.
    Digit(char),
    /// `KEYC_META|('a' + line - 10)` for lines 10..35.
    Meta(char),
    /// `KEYC_NONE` for line 36 and beyond.
    None,
}

/// tmux `mode_tree_build_lines` key assignment for a zero based visible line.
pub fn line_key(line: usize) -> LineKey {
    if line < 10 {
        LineKey::Digit((b'0' + line as u8) as char)
    } else if line < 36 {
        LineKey::Meta((b'a' + (line - 10) as u8) as char)
    } else {
        LineKey::None
    }
}

/// How tmux prints that key: `key_string_lookup_key` gives "0".."9" and
/// "M-a".."M-z", and an unkeyed line prints nothing.
pub fn line_key_label(line: usize) -> String {
    match line_key(line) {
        LineKey::Digit(c) => c.to_string(),
        LineKey::Meta(c) => format!("M-{}", c),
        LineKey::None => String::new(),
    }
}

/// tmux `mode_tree_key`: the visible line a bare digit selects.
pub fn digit_line(c: char) -> Option<usize> {
    if c.is_ascii_digit() {
        Some((c as u8 - b'0') as usize)
    } else {
        None
    }
}

/// tmux `mode_tree_key`: the visible line an `M-<letter>` selects.
pub fn meta_line(c: char) -> Option<usize> {
    let lower = c.to_ascii_lowercase();
    if lower.is_ascii_lowercase() {
        Some(10 + (lower as u8 - b'a') as usize)
    } else {
        None
    }
}

/// What tmux's `KEYC_LEFT` / `h` / `-` arm does, expressed as a decision:
///
/// ```text
/// if (line->flat || !current->expanded)
///         current = current->parent;
/// if (current == NULL)
///         mode_tree_up(mtd, 0);
/// else {
///         current->expanded = 0;
///         mtd->current = current->line;
/// }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollapseAction {
    /// Collapse this row (an index into the full row list) and select it.
    Collapse(usize),
    /// No parent to climb to: move the cursor up one visible line.
    MoveUp,
}

/// Resolve the Left/collapse key for the row at `idx` in the full row list.
pub fn collapse_action(
    kinds: &[RowKind],
    collapsed: &HashSet<usize>,
    idx: usize,
) -> CollapseAction {
    let flat = is_flat(kinds);
    let target = if flat || collapsed.contains(&idx) || !has_children(kinds, idx) {
        parent_of(kinds, idx)
    } else {
        Some(idx)
    };
    match target {
        Some(t) => CollapseAction::Collapse(t),
        None => CollapseAction::MoveUp,
    }
}

/// What tmux's `KEYC_RIGHT` / `l` / `+` arm does:
///
/// ```text
/// if (line->flat || current->expanded)
///         mode_tree_down(mtd, 0);
/// else if (!line->flat) {
///         current->expanded = 1;
/// }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpandAction {
    /// Expand this row.
    Expand(usize),
    /// Already expanded, or nothing to expand: move the cursor down one line.
    MoveDown,
}

/// Resolve the Right/expand key for the row at `idx` in the full row list.
pub fn expand_action(
    kinds: &[RowKind],
    collapsed: &HashSet<usize>,
    idx: usize,
) -> ExpandAction {
    if is_flat(kinds) || !collapsed.contains(&idx) || !has_children(kinds, idx) {
        ExpandAction::MoveDown
    } else {
        ExpandAction::Expand(idx)
    }
}

/// Whether a row has any child rows at all. A window with no panes listed and
/// a pane row are both leaves, and tmux never gives a leaf an expand marker.
pub fn has_children(kinds: &[RowKind], idx: usize) -> bool {
    let Some(k) = kinds.get(idx) else { return false };
    let d = depth(*k);
    matches!(kinds.get(idx + 1), Some(next) if depth(*next) > d)
}

/// tmux `mode_tree_key`, `KEYC_PPAGE` / `C-b` (mode-tree.c:1318-1325 in 3.7b):
///
/// ```text
/// for (i = 0; i < mtd->height; i++) {
///         if (mtd->current == 0)
///                 break;
///         mode_tree_up(mtd, 1);
/// }
/// ```
///
/// A page is the height of the list as drawn, not a fixed count, so a tall
/// chooser pages further than a short one (discussion #776).
pub fn page_up(current: usize, height: usize) -> usize {
    current.saturating_sub(height)
}

/// tmux `mode_tree_key`, `KEYC_NPAGE` / `C-f` (mode-tree.c:1326-1333): down
/// by the list height, stopping on the last line.
pub fn page_down(current: usize, len: usize, height: usize) -> usize {
    current.saturating_add(height).min(len.saturating_sub(1))
}

/// A key `mode_tree_key` gives a meaning that psmux's choosers spell with a
/// different key. Each one is turned into the key the chooser already
/// handles, so the alias and the original can never drift apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeKey {
    /// `q`, `C-g` (and Escape, `C-[`): `return (1)`, the mode exits.
    Exit,
    /// `C-p`, as Up.
    Up,
    /// `C-n`, as Down.
    Down,
    /// `C-b`, as Page Up.
    PageUp,
    /// `C-f`, as Page Down.
    PageDown,
    /// `h` and `-` in a tree, as Left (collapse).
    Collapse,
    /// `l` and `+` in a tree, as Right (expand).
    Expand,
}

/// Resolve a key to its `mode_tree_key` meaning when psmux spells that
/// meaning differently (mode-tree.c:1288-1412 in 3.7b). `tree` is true for
/// the tree chooser, whose rows have depth; the session and buffer choosers
/// are flat lists, where tmux's `line->flat` makes `h`/`l` plain movement,
/// which those choosers already do, so `h`, `l`, `+` and `-` are left alone
/// there.
///
/// Returns `None` for every key the chooser already handles itself.
pub fn mode_tree_alias(code: KeyCode, mods: KeyModifiers, tree: bool) -> Option<ModeKey> {
    let ctrl = mods.contains(KeyModifiers::CONTROL) && !mods.contains(KeyModifiers::ALT);
    let plain = !mods.contains(KeyModifiers::CONTROL) && !mods.contains(KeyModifiers::ALT);
    match code {
        KeyCode::Char(c) if ctrl => match c.to_ascii_lowercase() {
            'g' => Some(ModeKey::Exit),
            'p' => Some(ModeKey::Up),
            'n' => Some(ModeKey::Down),
            'b' => Some(ModeKey::PageUp),
            'f' => Some(ModeKey::PageDown),
            _ => None,
        },
        KeyCode::Char('q') if plain => Some(ModeKey::Exit),
        KeyCode::Char('h') | KeyCode::Char('-') if plain && tree => Some(ModeKey::Collapse),
        KeyCode::Char('l') | KeyCode::Char('+') if plain && tree => Some(ModeKey::Expand),
        _ => None,
    }
}

/// Which way `n` and `N` walk, tmux's `enum mode_tree_search_dir`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchDir {
    Forward,
    Backward,
}

/// The key that opens a chooser's search prompt. tmux `mode_tree_key` puts
/// `?`, `/` and `C-s` in one arm (mode-tree.c:1769-1776), each opening the
/// `(search) ` prompt with the direction set to forward.
pub fn opens_search(code: KeyCode, mods: KeyModifiers) -> bool {
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let alt = mods.contains(KeyModifiers::ALT);
    match code {
        KeyCode::Char('/') | KeyCode::Char('?') => !ctrl && !alt,
        KeyCode::Char(c) => ctrl && !alt && c.eq_ignore_ascii_case(&'s'),
        _ => false,
    }
}

/// The direction `n` (forward) or `N` (backward) repeats the last search in
/// (mode-tree.c:1777-1784). Any other key is not a repeat.
pub fn repeat_search(code: KeyCode, mods: KeyModifiers) -> Option<SearchDir> {
    if mods.contains(KeyModifiers::CONTROL) || mods.contains(KeyModifiers::ALT) {
        return None;
    }
    match code {
        KeyCode::Char('n') => Some(SearchDir::Forward),
        KeyCode::Char('N') => Some(SearchDir::Backward),
        _ => None,
    }
}

/// tmux `mode_tree_is_lowercase`: a search typed all in lower case ignores
/// case (`strcasestr`), and one with any upper case letter matches exactly
/// (`strstr`). The same smart case rule copy mode uses.
pub fn search_ignores_case(search: &str) -> bool {
    !search.chars().any(|c| c.is_uppercase())
}

/// Whether `text` contains `search`, as `strstr` or `strcasestr` decides.
pub fn search_hit(text: &str, search: &str, icase: bool) -> bool {
    if icase {
        text.to_lowercase().contains(&search.to_lowercase())
    } else {
        text.contains(search)
    }
}

/// tmux `mode_tree_search_forward` and `mode_tree_search_backward` over rows
/// kept in tree order (a session, then each window, then that window's
/// panes), which is the order tmux's walk visits items in: forward is the
/// next item in pre order, backward the previous, and both wrap around the
/// whole tree. The walk starts on the row after (or before) `current` and
/// stops when it comes back to `current`, which is never tested, so a search
/// whose only hit is the row already selected finds nothing and the cursor
/// stays where it is. Collapsed rows are walked too: tmux searches items,
/// not visible lines, and expands the hit's parents afterwards.
pub fn search_step(
    len: usize,
    current: usize,
    dir: SearchDir,
    mut hit: impl FnMut(usize) -> bool,
) -> Option<usize> {
    if len == 0 || current >= len {
        return None;
    }
    let mut i = current;
    loop {
        i = match dir {
            SearchDir::Forward => (i + 1) % len,
            SearchDir::Backward => (i + len - 1) % len,
        };
        if i == current {
            return None;
        }
        if hit(i) {
            return Some(i);
        }
    }
}

/// tmux `mode_tree_search_set`: every ancestor of the found item is expanded
/// so the item has a visible line to put the cursor on.
pub fn expand_ancestors(kinds: &[RowKind], collapsed: &mut HashSet<usize>, idx: usize) {
    let mut at = idx;
    while let Some(p) = parent_of(kinds, at) {
        collapsed.remove(&p);
        at = p;
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_issue1065_chooser_search.rs"]
mod tests_issue1065_chooser_search;

#[cfg(test)]
#[path = "../tests-rs/test_issue625_choose_tree_lines.rs"]
mod tests_issue625_choose_tree_lines;

#[cfg(test)]
#[path = "../tests-rs/test_disc776_chooser_parity.rs"]
mod tests_disc776_chooser_parity;

#[cfg(test)]
#[path = "../tests-rs/test_choose_tree_kind.rs"]
mod tests_choose_tree_kind;

#[cfg(test)]
#[path = "../tests-rs/test_issue912_choose_tree_template.rs"]
mod tests_issue912_choose_tree_template;

#[cfg(test)]
#[path = "../tests-rs/test_issue1160_expand_align.rs"]
mod tests_issue1160_expand_align;
