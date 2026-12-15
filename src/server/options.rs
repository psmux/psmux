use crate::option_array::OptionArray;
use crate::types::AppState;
use crate::server::option_catalog::WINDOW_OPTION_NAMES;

/// Upper bound for `repeat-time`, in milliseconds. tmux declares the option as
/// a number with minimum 0 and maximum 2000000 in options-table.c, so psmux
/// refuses anything outside that range on every route (#606).
pub(crate) const REPEAT_TIME_MAX_MS: i64 = 2_000_000;

/// Push the stored `codepoint-widths` array into the process-global width
/// table that every width decision reads, its elements in index order so a
/// later element wins (utf8.c:412-436 at tag 3.8, `utf8_update_width_cache`,
/// walks the array from the first element).
///
/// tmux calls it from `options_push_changes` (options.c:1460-1461) so a live
/// `set -s codepoint-widths ...` affects the very next character drawn rather
/// than waiting for a server restart. [`set_array_option`] and
/// [`unset_array_option`] call it the same way.
fn sync_codepoint_widths(app: &AppState) {
    vt100::set_codepoint_widths(&codepoint_width_entries(app));
}

/// The `codepoint-widths` elements in index order, as the width table is
/// built from them.
pub(crate) fn codepoint_width_entries(app: &AppState) -> Vec<&str> {
    app.codepoint_widths.iter().map(|(_, entry)| entry).collect()
}

/// `warm-pool-size N`: how many spare shells to keep pre spawned.
///
/// The number that matters is not "is there a spare" but "has the spare
/// finished starting". One spare guarantees the first creation is instant and
/// guarantees nothing about the second, because the second gets the refill the
/// first triggered, which is a shell that started moments ago. Depth is the
/// only cure. Clamped to [`WARM_POOL_SIZE_MAX`] because every spare is a real
/// process; `0` disables the pool, matching `set -g warm off` / `PSMUX_NO_WARM`.
/// A value that is not a number leaves the pool untouched, as with every other
/// numeric option here.
pub(crate) fn set_warm_pool_size(app: &mut AppState, value: &str) {
    let Ok(n) = value.trim().parse::<usize>() else { return };
    let n = n.min(crate::types::WARM_POOL_SIZE_MAX);
    app.warm_pane.target = n;
    if n == 0 {
        app.warm_pane.kill_all();
    }
    // Shrinking below the current depth: drop the surplus now rather than
    // waiting for creations to drain it, so the memory the user just asked to
    // give back is actually given back. Newest first, keeping the spares whose
    // shells are furthest through starting.
    app.warm_pane.trim_to(n);
    crate::warm_trace!("pool: target set to {} (depth={})", n, app.warm_pane.len());
}

/// The array option `base` names, where the server keeps it. command-alias is
/// not here: the connection threads read it too, so it lives behind its own
/// lock (crate::command_alias). Every other array option that has moved onto
/// crate::option_array is answered here, so set, `-a`, `-u` and show reach it
/// through the functions below on every route.
fn array_option_mut<'a>(app: &'a mut AppState, base: &str) -> Option<&'a mut OptionArray> {
    match base {
        "codepoint-widths" => Some(&mut app.codepoint_widths),
        crate::pane_colours::OPTION => Some(&mut app.pane_colours.global),
        "status-format" => Some(&mut app.status_format),
        "terminal-features" => Some(&mut app.terminal_features),
        "terminal-overrides" => Some(&mut app.terminal_overrides),
        crate::user_keys::OPTION => Some(&mut app.user_keys),
        "update-environment" => Some(&mut app.update_environment),
        _ => None,
    }
}

fn array_option<'a>(app: &'a AppState, base: &str) -> Option<&'a OptionArray> {
    match base {
        "codepoint-widths" => Some(&app.codepoint_widths),
        crate::pane_colours::OPTION => Some(&app.pane_colours.global),
        "status-format" => Some(&app.status_format),
        "terminal-features" => Some(&app.terminal_features),
        "terminal-overrides" => Some(&app.terminal_overrides),
        crate::user_keys::OPTION => Some(&app.user_keys),
        "update-environment" => Some(&app.update_environment),
        _ => None,
    }
}

/// True for an array option this file stores, as the bare name or `name[...]`.
pub(crate) fn is_stored_array_option(name: &str) -> bool {
    crate::option_array::is_array_name(name)
        .is_some_and(|spec| spec.name != crate::command_alias::OPTION)
}

/// `set-option NAME VALUE` (with `-a` when `append`) on an array option or one
/// of its elements (cmd-set-option.c:194-225).
pub(crate) fn set_array_option(app: &mut AppState, name: &str, value: &str, append: bool) -> Result<(), String> {
    let (base, key) = crate::option_array::parse_name(name)?;
    let spec = crate::option_array::spec(base).ok_or_else(|| format!("invalid option: {}", name))?;
    let base = spec.name;
    // pane-colours holds colours (#980): each is checked and kept in tmux's
    // spelling, and `-a` on one element sets it, as options_array_set does
    // for a colour.
    let (value, append) = if base == crate::pane_colours::OPTION {
        (crate::pane_colours::global_value(key.as_ref(), value)?, append && key.is_none())
    } else {
        (value.to_string(), append)
    };
    let array = array_option_mut(app, base).ok_or_else(|| format!("invalid option: {}", name))?;
    array.apply_set(key, &value, append, spec);
    array_option_changed(app, base);
    Ok(())
}

/// `set-option -u`: one element, or the whole array back to its default
/// (options.c:1275, `options_remove_or_default`).
pub(crate) fn unset_array_option(app: &mut AppState, name: &str) -> Result<(), String> {
    let (base, key) = crate::option_array::parse_name(name)?;
    let spec = crate::option_array::spec(base).ok_or_else(|| format!("invalid option: {}", name))?;
    let base = spec.name;
    let array = array_option_mut(app, base).ok_or_else(|| format!("invalid option: {}", name))?;
    array.apply_unset(key, spec);
    array_option_changed(app, base);
    Ok(())
}

/// What a change to the array `base` sets off, as tmux's
/// `options_push_changes` (options.c:1460-1461 at tag 3.8) does.
fn array_option_changed(app: &mut AppState, base: &str) {
    if base == "codepoint-widths" {
        sync_codepoint_widths(app);
    }
    // options.c:1411-1414: every pane's default palette is rebuilt.
    if base == crate::pane_colours::OPTION {
        app.pane_colours.changed();
    }
}

/// The value as `#{NAME}` and `show -v NAME[N]` give it: one element, or the
/// whole array joined with spaces (options.c:590-614, `options_to_string`).
pub(crate) fn array_option_value(app: &AppState, name: &str) -> String {
    let Ok((base, key)) = crate::option_array::parse_name(name) else {
        return String::new();
    };
    let Some(array) = array_option(app, crate::option_array::canonical_base(base)) else {
        return String::new();
    };
    match key {
        Some(key) => array.get(&key).unwrap_or_default().to_string(),
        None => array.joined(),
    }
}

/// `show-options` text for an array option (cmd-show-options.c:156-192): a
/// `name[N] value` line per element for the bare name, the one line for
/// `name[N]`, and only the values with `-v`.
pub(crate) fn array_option_show_lines(app: &AppState, name: &str, values_only: bool) -> String {
    array_option_show_lines_scoped(app, name, values_only, false, false)
}

/// The array option `base` as `show-options` reads it: with `global` the
/// global array a session array option (update-environment) may be shadowing.
pub(crate) fn array_option_scoped<'a>(app: &'a AppState, base: &str, global: bool) -> Option<&'a OptionArray> {
    if global && is_session_array_option(base) && session_overrides(app, base) {
        app.session_array_globals.get(base)
    } else {
        array_option(app, base)
    }
}

/// [`array_option_show_lines`] for the table `-g` and `-A` pick. For a
/// session array option (update-environment) `global` reads the global array
/// the session may be shadowing, and `mark_inherited` puts tmux's `*` after
/// the name of each line the session inherits (cmd-show-options.c:197,
/// measured on tmux 3.8 as `update-environment[0]* DISPLAY`).
pub(crate) fn array_option_show_lines_scoped(
    app: &AppState,
    name: &str,
    values_only: bool,
    global: bool,
    mark_inherited: bool,
) -> String {
    let Ok((base, key)) = crate::option_array::parse_name(name) else {
        return String::new();
    };
    let session_array = is_session_array_option(base);
    let Some(array) = array_option_scoped(app, base, global) else {
        return String::new();
    };
    let text = array_show_text(array, base, key, values_only);
    if values_only || !mark_inherited || global || !session_array || session_overrides(app, base) {
        return text;
    }
    text.split_inclusive('\n')
        .map(|line| match line.find([' ', '\n']) {
            Some(at) => format!("{}*{}", &line[..at], &line[at..]),
            None => format!("{}*", line),
        })
        .collect()
}

fn array_show_text(array: &OptionArray, base: &str, key: Option<crate::option_array::ArrayKey>, values_only: bool) -> String {
    match key {
        None => array.show_lines(base, values_only),
        Some(key) => match array.get(&key) {
            Some(value) if values_only => format!("{}\n", value),
            Some(value) => format!("{}[{}] {}\n", base, key, crate::option_array::show_value(value)),
            // No such element: tmux still prints the line, its value the
            // empty string options_to_string gives (options.c:729-730) as
            // args_escape writes it (arguments.c:613-615), and with -v an
            // empty line (cmd-show-options.c:192-194).
            None if values_only => "\n".to_string(),
            None => format!("{}[{}] ''\n", base, key),
        },
    }
}

/// Parse a main-pane-width / main-pane-height value.
///
/// tmux keeps both as strings (options-table.c:1466-1480, defaults "24" and
/// "80") holding a cell count or a percentage ("This may be a percentage,
/// for example '10%'"), and resolves them when the layout is applied
/// (layout_set_main_v: args_string_percentage of the window less the
/// border). They used to be stored as a bare number read as a PERCENT, so
/// `main-pane-width 50` gave a 59 column pane on 120 columns and the
/// default gave 71 instead of 80. A value that is neither a number nor `N%`
/// leaves the current setting alone, as both setters always did.
pub(crate) fn parse_main_pane_size(value: &str) -> Option<String> {
    let v = value.trim();
    v.strip_suffix('%').unwrap_or(v).trim().parse::<u16>().ok()?;
    Some(v.to_string())
}

pub(crate) fn is_window_option(name: &str) -> bool {
    WINDOW_OPTION_NAMES.contains(&name)
}

/// True when a `-w` write for `name` belongs on the WINDOW rather than in the
/// global store (#648).
///
/// tmux decides scope from the option NAME, not from the flag:
/// `options_scope_from_name` looks the name up in the options table and uses
/// the scope declared there, so `set -w status-left x` in tmux still writes the
/// session option. psmux follows the same rule, so `-w` on a session or server
/// option keeps behaving exactly as it did.
///
/// User options (`@...`) carry no table entry, so tmux gives them the scope of
/// the FLAGS: `setw @k v` / `set -w @k v` store on the target window's own
/// table (options_scope_from_flags), where `show-options -w` lists them and
/// `#{@k}` finds them for that window's panes. They used to land in the
/// session store, so `show -w` came back empty and every window saw the value
/// (#795 follow up). The format expander resolves `@` names through the
/// window now ([`pane_user_option`]), so the write has a reader.
pub(crate) fn is_window_scoped_write(name: &str) -> bool {
    is_window_option(name)
        || is_window_local_only(name)
        || name.starts_with('@')
        || crate::pane_colours::is_name(name)
}

/// Window options a window can override (`set -w`) that `show-options -w`
/// lists only for a window that holds one. `pane-base-index` is a window
/// option in tmux (options-table.c:1552-1554) read from each window's own
/// table (window.c:1124, :1162); the global value keeps living in
/// `AppState::pane_base_index`, and `AppState::pane_base_index_of` resolves
/// a window's own value over it.
const WINDOW_LOCAL_ONLY: &[&str] = &["pane-base-index"];

pub(crate) fn is_window_local_only(name: &str) -> bool {
    WINDOW_LOCAL_ONLY.contains(&name)
}

/// The table options a window listing goes through: the window ones, and a
/// [`WINDOW_LOCAL_ONLY`] one window `idx` holds. A named `show -w` looks for
/// the window's own value in that listing, so it has to be there. The global
/// table (`-wg`) lists the window ones alone.
pub(crate) fn listed_window_options(
    app: &AppState,
    idx: usize,
    global: bool,
) -> impl Iterator<Item = &'static str> + '_ {
    let held = WINDOW_LOCAL_ONLY
        .iter()
        .filter(move |name| !global && window_local_option(app, idx, name).is_some());
    WINDOW_OPTION_NAMES.iter().chain(held).copied()
}

/// The `target` spelling [`apply_set_window_option`] and
/// [`window_option_value_for_target`] read as tmux's `global_w_options` table
/// rather than one window: `set -gw @k v` and `show -gw @k`. Only user options
/// live there; a catalog window option at `-gw` keeps using the typed global
/// store it always has. Not a target a user can type.
pub(crate) const GLOBAL_WINDOW_TABLE: &str = "\u{1}global-window";

/// Does `set-option` with these flags write a user option to the GLOBAL window
/// table (`set -gw @k`, `setw -g @k`)?
pub(crate) fn is_global_window_user_write(window_flag: bool, global_flag: bool, name: &str) -> bool {
    window_flag && global_flag && name.starts_with('@')
}

/// The tables a user option has outside the windows and panes (#1153).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum UserOptionScope {
    /// `-s`: tmux's `global_options`.
    Server,
    /// `-g`: tmux's `global_s_options`.
    GlobalSession,
    /// No scope flag: the session's own table.
    Session,
}

/// The table `set-option` flags pick for a user option, or `None` when they
/// name a window or a pane. `-s` counts before any other flag
/// (options_scope_from_flags, options.c:1090 at tag 3.8).
pub(crate) fn user_option_scope(flags: &str, window_command: bool) -> Option<UserOptionScope> {
    if flags.contains('s') {
        Some(UserOptionScope::Server)
    } else if window_command || flags.contains('w') || flags.contains('p') {
        None
    } else if flags.contains('g') {
        Some(UserOptionScope::GlobalSession)
    } else {
        Some(UserOptionScope::Session)
    }
}

/// The map behind one scope.
pub(crate) fn user_option_store(
    app: &AppState,
    scope: UserOptionScope,
) -> &std::collections::HashMap<String, String> {
    match scope {
        UserOptionScope::Server => &app.server_user_options,
        UserOptionScope::GlobalSession => &app.global_session_user_options,
        UserOptionScope::Session => &app.session_user_options,
    }
}

/// `set-option [-u|-a|-o|-q] @name [value]` on one of those tables. Returns
/// `""` or `ERROR: ...` like the window writer.
pub(crate) fn apply_set_user_option(
    app: &mut AppState,
    scope: UserOptionScope,
    option: &str,
    value: &str,
    unset: bool,
    append: bool,
    only_if_unset: bool,
    quiet: bool,
) -> String {
    let store = match scope {
        UserOptionScope::Server => &mut app.server_user_options,
        UserOptionScope::GlobalSession => &mut app.global_session_user_options,
        UserOptionScope::Session => &mut app.session_user_options,
    };
    write_user_option(store, option, value, unset, append, only_if_unset, quiet)
}

/// The write itself, shared with the global window table. `-u`, `-a` and
/// `-o` look at that one table, never at a parent (options_get_only,
/// cmd-set-option.c).
fn write_user_option(
    store: &mut std::collections::HashMap<String, String>,
    option: &str,
    value: &str,
    unset: bool,
    append: bool,
    only_if_unset: bool,
    quiet: bool,
) -> String {
    if unset {
        store.remove(option);
        return String::new();
    }
    if only_if_unset && store.contains_key(option) {
        return if quiet { String::new() } else { format!("ERROR: already set: {}", option) };
    }
    let value = if append {
        format!("{}{}", store.get(option).map(String::as_str).unwrap_or(""), value)
    } else {
        value.to_string()
    };
    store.insert(option.to_string(), value);
    String::new()
}

/// Which table a `show-options <@name>` query reads (options_scope_from_flags).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum UserOptionTable {
    /// `-s`: the server table.
    Server,
    /// `-g`: the global session table.
    GlobalSession,
    /// No scope flag: the session's own table; with `-A` (`inherited`) its
    /// parent, the global session table, too.
    Session { inherited: bool },
    /// `-w`: the target window's own table; with `-A` (`inherited`) its
    /// parent, the global window table, too.
    Window { inherited: bool },
    /// `-wg`: the global window table.
    GlobalWindow,
}

/// One user option as `show-options` sees it: `Some((value, inherited))` when
/// the chosen table (or, for `-wA`, its parent) holds it, `None` when nothing
/// does, which tmux reports as "invalid option: @name" (cmd-show-options.c
/// cmd_show_options_exec: `if (o == NULL) ... invalid option`). An empty
/// value is still SET (`set @k ''` then `show @k` prints `@k ''`).
pub(crate) fn lookup_user_option(
    app: &AppState,
    name: &str,
    target: &str,
    table: UserOptionTable,
) -> Option<(String, bool)> {
    // `@u[0]` reads @u (option_catalog::read_name).
    let name = crate::server::option_catalog::read_name(name);
    match table {
        UserOptionTable::Server => app.server_user_options.get(name).map(|v| (v.clone(), false)),
        UserOptionTable::GlobalSession => {
            app.global_session_user_options.get(name).map(|v| (v.clone(), false))
        }
        UserOptionTable::Session { inherited } => {
            if let Some(value) = app.session_user_options.get(name) {
                return Some((value.clone(), false));
            }
            if inherited {
                return app.global_session_user_options.get(name).map(|v| (v.clone(), true));
            }
            None
        }
        UserOptionTable::GlobalWindow => {
            app.global_window_user_options.get(name).map(|v| (v.clone(), false))
        }
        UserOptionTable::Window { inherited } => {
            let index = resolve_option_target_window(app, target).ok()?;
            if let Some(value) = window_local_option(app, index, name) {
                return Some((value.to_string(), false));
            }
            if inherited {
                return app.global_window_user_options.get(name).map(|v| (v.clone(), true));
            }
            None
        }
    }
}

/// The user option lines of a `show-options` listing, sorted by name. The
/// server listing prints each one as a named query does. The session ones
/// keep the `name "value"` form that listing has always had, and their caller
/// strips the names for `-v`.
pub(crate) fn render_user_option_listing(app: &AppState, table: UserOptionTable, values_only: bool) -> String {
    let mut entries: std::collections::BTreeMap<&String, &String> = Default::default();
    match table {
        UserOptionTable::Server => {
            entries.extend(&app.server_user_options);
            return entries
                .into_iter()
                .map(|(name, value)| render_user_option_line(name, value, false, values_only))
                .collect();
        }
        UserOptionTable::GlobalSession => entries.extend(&app.global_session_user_options),
        UserOptionTable::Session { inherited } => {
            if inherited {
                entries.extend(&app.global_session_user_options);
            }
            entries.extend(&app.session_user_options);
        }
        // render_window_options_for prints the window tables.
        UserOptionTable::Window { .. } | UserOptionTable::GlobalWindow => {}
    }
    entries.into_iter().map(|(name, value)| format!("{} \"{}\"\n", name, value)).collect()
}

/// The text `show-options` prints for one user option: `name value`, with a
/// `*` on an inherited name and tmux's quoting (an empty value prints `''`),
/// or the bare value with `-v`.
pub(crate) fn render_user_option_line(name: &str, value: &str, inherited: bool, values_only: bool) -> String {
    if values_only {
        return format!("{}\n", value);
    }
    let shown = if value.is_empty() {
        "''".to_string()
    } else {
        crate::util::quote_arg_if_needed(value)
    };
    format!("{}{} {}\n", name, if inherited { "*" } else { "" }, shown)
}

/// `show-options -w [-g] <name>` for one target: the global window table for
/// [`GLOBAL_WINDOW_TABLE`], the resolved window otherwise.
pub(crate) fn window_option_value_for_target(app: &AppState, name: &str, target: &str) -> String {
    // `mode-keys[0]` reads mode-keys (option_catalog::read_name).
    let name = crate::server::option_catalog::read_name(name);
    if target == GLOBAL_WINDOW_TABLE {
        return app.global_window_user_options.get(name).cloned().unwrap_or_default();
    }
    let index = resolve_option_target_window(app, target).ok();
    get_window_option_value_for(app, name, index)
}

/// Resolve a raw `-t` target to the position of an existing window.
///
/// Every window-scoped option route funnels through here so `-t s:zero`,
/// `-t s:1`, `-t @3`, `-t :$` and a bare `-t s` all mean the same window they
/// mean for `select-window`. The route this replaces kept only the numeric
/// half of the parsed target and threw the NAME away, so `-t "s:zero"`
/// resolved to the active window and the reporter's targeted write landed
/// somewhere else entirely (#648).
///
/// An empty target is the active window, which is what tmux does when `-t` is
/// omitted (cmd-find.c falls back to the current window).
pub(crate) fn resolve_option_target_window(app: &AppState, raw: &str) -> Result<usize, String> {
    let raw = raw.trim().trim_matches('"');
    if raw.is_empty() {
        return Ok(app.active_idx);
    }
    // A pane target (`%N`, or `sess:win.pane`) names the window that holds it,
    // exactly as tmux's window resolution does for a pane spec.
    let parsed = crate::cli::parse_target(raw);
    if parsed.pane_is_id && parsed.window.is_none() && parsed.window_name.is_none() {
        if let Some(pane_id) = parsed.pane {
            return crate::tree::find_pane_by_id_global(app, pane_id)
                .map(|(window_index, _)| window_index)
                .ok_or_else(|| format!("can't find pane: %{}", pane_id));
        }
    }
    // `-t <session>` with no window part is the session's CURRENT window
    // (cmd-find.c: a session-only target resolves to `s->curw`). Without this
    // the bare session spelling every existing caller uses — `show-options -w
    // -v -t mysession automatic-rename` — would be read as a window NAMED
    // "mysession" and refused.
    if parsed.window.is_none() && parsed.window_name.is_none() && parsed.pane.is_none() {
        return Ok(app.active_idx);
    }
    app.resolve_window_spec(raw, false)?
        .pos()
        .ok_or_else(|| format!("can't find window: {}", raw))
}

/// The window's OWN value for `name`, or `None` when it inherits.
///
/// Borrowing on purpose: the render loop resolves several of these per frame
/// (`window-status-format` once per window, `remain-on-exit` once per reap)
/// and the overwhelmingly common answer is "this window set nothing", which
/// must not cost an allocation. Callers that already hold the typed global in
/// an `AppState` field use this and fall back to the field.
pub(crate) fn window_local_option<'a>(
    app: &'a AppState,
    window_index: usize,
    name: &str,
) -> Option<&'a str> {
    app.windows
        .get(window_index)?
        .window_options
        .get(name)
        .map(String::as_str)
}

/// Effective value of a window option for one window: the window's own entry,
/// else whatever the global store reports (`get_option_value`).
///
/// This is tmux's `options_get`, which walks from the window's table up to
/// `global_w_options` (options.c), and it is what `show-options -w` reports.
pub(crate) fn resolve_window_option(app: &AppState, window_index: usize, name: &str) -> String {
    if let Some(value) = window_local_option(app, window_index, name) {
        return value.to_string();
    }
    get_option_value(app, name)
}

/// Boolean form of [`resolve_window_option`] for a caller that already holds
/// the global as a typed `AppState` field. No allocation when the window
/// inherits, which is every window until someone writes to one.
pub(crate) fn window_flag(
    app: &AppState,
    window_index: usize,
    name: &str,
    global: bool,
) -> bool {
    match window_local_option(app, window_index, name) {
        Some(value) => matches!(value, "on" | "true" | "1" | "yes"),
        None => global,
    }
}

/// [`window_flag`] for a caller that already holds the `Window`, so a loop
/// that iterates `app.windows` mutably can resolve inside the loop instead of
/// collecting every window's answer into a per-tick `Vec` first. No
/// allocation on either path.
pub(crate) fn win_flag(window: &crate::types::Window, name: &str, global: bool) -> bool {
    match window.window_options.get(name).map(String::as_str) {
        Some(value) => matches!(value, "on" | "true" | "1" | "yes"),
        None => global,
    }
}

/// The `remain-on-exit` a window resolves to: its own `set -w` value, then
/// the global one (options.c walks the window table, then global_w_options).
pub(crate) fn win_remain_on_exit(
    window: &crate::types::Window,
    global: crate::types::RemainOnExit,
) -> crate::types::RemainOnExit {
    window
        .window_options
        .get("remain-on-exit")
        .and_then(|value| crate::types::RemainOnExit::parse(value))
        .unwrap_or(global)
}

/// The `remain-on-exit-format` a pane resolves to: its own `set -p` text,
/// its window's, then the global one.
pub(crate) fn remain_on_exit_format(
    app: &AppState,
    window: &crate::types::Window,
    pane: &crate::types::Pane,
) -> String {
    pane.pane_options
        .get("remain-on-exit-format")
        .or_else(|| window.window_options.get("remain-on-exit-format"))
        .cloned()
        .unwrap_or_else(|| get_option_value(app, "remain-on-exit-format"))
}

/// [`window_number`] for a caller that already holds the `Window`.
pub(crate) fn win_number(window: &crate::types::Window, name: &str, global: u64) -> u64 {
    window
        .window_options
        .get(name)
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(global)
}

/// Numeric form of [`resolve_window_option`]. A window-local value that does
/// not parse falls back to the global, the same way every numeric setter in
/// this file leaves the current setting alone on a bad value.
pub(crate) fn window_number(
    app: &AppState,
    window_index: usize,
    name: &str,
    global: u64,
) -> u64 {
    window_local_option(app, window_index, name)
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(global)
}

/// Write one window-scoped option onto ONE window (`set-option -w -t <window>`).
///
/// Returns the reply string the CLI prints: empty on success, `ERROR: ...`
/// otherwise. A name that is not window scoped is reported rather than
/// silently stored, because a stored no-op is exactly the failure mode #580
/// fixed for pane options.
pub(crate) fn set_window_option(
    app: &mut AppState,
    window_index: usize,
    name: &str,
    value: &str,
) -> Result<(), String> {
    crate::server::option_catalog::validate_option_value(name, value)?;
    if crate::pane_style::is_name(name) {
        crate::pane_style::validate(name, value)?;
    }
    let Some(window) = app.windows.get_mut(window_index) else {
        return Err(format!("can't find window: {}", window_index));
    };
    window.window_options.insert(name.to_string(), value.to_string());
    crate::pane_style::note_set(app, name);
    if name == crate::scroll_on_clear::OPTION {
        app.scroll_on_clear.changed();
    }
    if name == crate::cursor_colour::OPTION {
        app.cursor_colour.changed();
    }
    Ok(())
}

/// The whole of `set-option -w [-u|-a|-o] [-q] -t <window> <name> [value]`,
/// shared by the TCP/CLI route, the in-TUI command prompt and the config file
/// so all three land the same write (#648).
///
/// Returns the reply the caller prints: empty on success, `ERROR: ...`
/// otherwise. Never a silent stored no-op — a swallowed option write looks
/// exactly like success to a script that only reads exit codes, which is the
/// failure #580 fixed for pane options and #648 for window ones.
pub(crate) fn apply_set_window_option(
    app: &mut AppState,
    target: &str,
    option: &str,
    value: &str,
    unset: bool,
    append: bool,
    only_if_unset: bool,
    quiet: bool,
) -> String {
    if target == GLOBAL_WINDOW_TABLE {
        // `set -gw @k`: tmux's global_w_options table, which every window's
        // own table inherits from.
        return write_user_option(
            &mut app.global_window_user_options,
            option, value, unset, append, only_if_unset, quiet,
        );
    }
    // pane-colours keeps its own window tables (#980).
    if crate::pane_colours::is_name(option) {
        return crate::pane_colours::apply_set(
            app,
            crate::pane_colours::Scope::Window,
            target,
            option,
            value,
            unset,
            append,
            only_if_unset,
            quiet,
        );
    }
    let index = match resolve_option_target_window(app, target) {
        Ok(index) => index,
        Err(error) => return format!("ERROR: {}", error),
    };
    if unset {
        unset_window_option(app, index, option);
        // `automatic-rename` predates the window store and also answers from
        // `Window::manual_rename` (#266). Unsetting the option has to clear
        // that flag too, otherwise the window keeps reporting `off` from a
        // second, invisible per window store.
        if let Some(window) = app.windows.get_mut(index) {
            match option {
                "automatic-rename" => window.manual_rename = false,
                "window-size" => window.window_size = None,
                _ => {}
            }
        }
        if option == "window-size" {
            refresh_window_sizes(app);
        }
        // The window's label row comes or goes (#288, #1175).
        if option == "pane-border-status" {
            crate::tree::resize_all_panes(app);
        }
        return String::new();
    }
    if only_if_unset && window_local_option(app, index, option).is_some() {
        if quiet {
            return String::new();
        }
        return format!("ERROR: already set: {}", option);
    }
    let value = if append && crate::pane_style::is_name(option) {
        // A style appends with a comma, to the window's own value (#1175).
        crate::pane_style::appended(option, window_local_option(app, index, option), value)
    } else if append && option.starts_with('@') {
        // A user option appends to what THIS window stores (tmux reads the
        // target table with options_get_only for a user option).
        format!("{}{}", window_local_option(app, index, option).unwrap_or(""), value)
    } else if append {
        format!("{}{}", resolve_window_option(app, index, option), value)
    } else {
        value.to_string()
    };
    if let Err(error) = set_window_option(app, index, option, &value) {
        return format!("ERROR: {}", error);
    }
    // Side effects the global setter performs, applied to the targeted window
    // only. `set -w automatic-rename on` re-arms the rename loop for THIS
    // window the way `set -g` does for the active one (options.rs
    // apply_set_option), and `window-size` keeps its dedicated field so
    // resize-window and the layout code keep reading one value.
    match option {
        "automatic-rename" => {
            if matches!(value.as_str(), "on" | "true" | "1" | "yes") {
                if let Some(window) = app.windows.get_mut(index) {
                    window.manual_rename = false;
                }
            }
        }
        "window-size" => {
            if let Some(window) = app.windows.get_mut(index) {
                window.window_size = Some(value.clone());
            }
            refresh_window_sizes(app);
        }
        "pane-border-status" => crate::tree::resize_all_panes(app),
        _ => {}
    }
    String::new()
}

/// A window's `window-size` changed: size the windows again now, as tmux does
/// after every `set-option` and `set-option -u` (cmd-set-option.c:199, :382,
/// `options_push_changes` calling `recalculate_sizes`, options.c:1471). The
/// global write does the same in the server loop.
fn refresh_window_sizes(app: &mut AppState) {
    if crate::resize_window::refresh_dynamic_window_sizes(app) {
        crate::tree::resize_all_panes(app);
    }
}

/// Remove one window's own value so it inherits again (`set-option -w -u`).
///
/// tmux's `-u` at window scope is `options_remove`, NOT a write of the table
/// default: the entry goes away and the window follows `global_w_options`
/// from then on (options.c `options_remove_or_default`, which only defaults
/// when the table being edited IS one of the global ones).
pub(crate) fn unset_window_option(app: &mut AppState, window_index: usize, name: &str) {
    if let Some(window) = app.windows.get_mut(window_index) {
        window.window_options.remove(name);
    }
    if name == crate::scroll_on_clear::OPTION {
        app.scroll_on_clear.changed();
    }
    if name == crate::cursor_colour::OPTION {
        app.cursor_colour.changed();
    }
}

// ── Session scope (#803) ────────────────────────────────────────────────────
//
// tmux keeps a table per session whose parent is the global session table:
// `set` without -g writes the session table, `set -u` removes the entry so the
// global shows through again (options_remove_or_default only writes a default
// into a GLOBAL table, options.c), and a read walks session then global
// (options_get). psmux used to have the one store, so a session write replaced
// the global and `-u` reset both to the built in default.
//
// psmux runs one session per server. The typed AppState fields every reader
// already uses (prefix_key, status_left, ...) therefore hold the value the
// session USES, and what is kept on the side is the GLOBAL value an override
// shadows, in `AppState::session_option_globals`. No reader has to change,
// and a server whose session overrides nothing (every server until someone
// runs `set` without -g at runtime) behaves exactly as before. "Global" is
// global to that server: a session in another server is never touched by
// either scope, the same as `set-environment -g`.

/// True for an option tmux keeps in the SESSION table, as the catalog marks it.
/// Only these get a session entry; every other name keeps its single store.
pub(crate) fn is_session_option(name: &str) -> bool {
    crate::server::option_catalog::option_definition(option_base(name))
        .is_some_and(|d| d.scope == crate::server::option_catalog::OptionScope::Session)
}

/// The option a name refers to: an array element (`update-environment[3]`)
/// belongs to its array, so the session table's entry is the array's.
fn option_base(name: &str) -> &str {
    if is_stored_array_option(name) {
        if let Ok((base, _)) = crate::option_array::parse_name(name) {
            return base;
        }
    }
    name
}

/// True for an array option kept in the session table (update-environment),
/// as the bare name or one element.
fn is_session_array_option(name: &str) -> bool {
    is_stored_array_option(name) && is_session_option(name)
}

/// Does the session hold its own value for `name`?
pub(crate) fn session_overrides(app: &AppState, name: &str) -> bool {
    app.session_option_globals.contains_key(option_base(name))
}

/// What the GLOBAL session table holds for `name` (`show -g`).
pub(crate) fn global_session_option_value(app: &AppState, name: &str) -> String {
    if is_session_array_option(name) {
        let Some(global) = app.session_array_globals.get(option_base(name)) else {
            return get_option_value(app, name);
        };
        return match crate::option_array::parse_name(name) {
            Ok((_, Some(key))) => global.get(&key).unwrap_or_default().to_string(),
            _ => global.joined(),
        };
    }
    match app.session_option_globals.get(name) {
        Some(Some(value)) => value.clone(),
        Some(None) => crate::server::option_catalog::default_for(name)
            .unwrap_or("")
            .to_string(),
        None => get_option_value(app, name),
    }
}

/// A shadowed global is stored as text, so spell a key or a flag the way
/// `show` would (a flag is `on` or `off`, options_to_string in options.c).
fn canonical_global_value(name: &str, value: &str) -> String {
    match name {
        "prefix" | "prefix2" if !value.is_empty() => crate::config::parse_option_key(value, false)
            .map(|key| crate::config::format_option_key(&key))
            .unwrap_or_else(|_| value.to_string()),
        _ if is_boolean_option(name) => match value.to_ascii_lowercase().as_str() {
            "on" | "true" | "1" | "yes" => "on".to_string(),
            "off" | "false" | "0" | "no" => "off".to_string(),
            _ => value.to_string(),
        },
        // A colour in the form show prints it (`1` as `red`), as
        // apply_set_option keeps the typed field (#948).
        "status-bg" | "status-fg" => crate::style::option_colour_name(value)
            .unwrap_or_else(|| value.to_string()),
        _ => value.to_string(),
    }
}

/// `set-option [-u|-a|-o|-q] <session option> [value]` without `-g`, shared by
/// the CLI/TCP routes and the config parser (command prompt, key bindings,
/// a runtime source-file). Returns `""` or `ERROR: ...` like the window writer.
///
/// The first write remembers the global it shadows, then writes the typed
/// field; an empty value with no -a toggles a boolean against the session's
/// current value; `-o` asks the session table only (cmd-set-option.c uses
/// options_get_only on the target table).
pub(crate) fn apply_set_session_option(
    app: &mut AppState,
    option: &str,
    value: &str,
    unset: bool,
    append: bool,
    only_if_unset: bool,
    quiet: bool,
) -> String {
    if unset {
        unset_session_option(app, option);
        return String::new();
    }
    if is_session_array_option(option) {
        return set_session_array(app, option, value, append, only_if_unset, quiet);
    }
    if only_if_unset && session_overrides(app, option) {
        return if quiet { String::new() } else { format!("ERROR: already set: {}", option) };
    }
    // An explicit empty value on a string option (`set status-left ""`) is a
    // real value, as it is at global scope.
    let toggle = value.is_empty() && !append && is_boolean_option(option);
    if append {
        if let Err(error) = crate::server::option_catalog::validate_option_append(option) {
            return format!("ERROR: {}", error);
        }
    }
    let new_value = if toggle {
        toggled_value(option, &get_option_value(app, option))
    } else if append {
        crate::server::option_catalog::appended_value(
            option,
            &crate::format::lookup_option_pub(option, app).unwrap_or_default(),
            value,
        )
    } else {
        value.to_string()
    };
    if let Err(error) = crate::server::option_catalog::validate_option_value(option, &new_value) {
        return format!("ERROR: {}", error);
    }
    if !session_overrides(app, option) {
        let global = app
            .user_set_options
            .contains(option)
            .then(|| get_option_value(app, option));
        app.session_option_globals.insert(option.to_string(), global);
    }
    match apply_set_option(app, option, &new_value, quiet) {
        Ok(()) => String::new(),
        Err(error) => format!("ERROR: {}", error),
    }
}

/// `set-option [-a|-o] <session array option>[key] value` without `-g`.
///
/// tmux's session table starts without the option, and the first write
/// creates it there empty (cmd-set-option.c:194-225 on the session's
/// options), so the session's array holds only what was written to it: an
/// element alone, or `-a` with nothing before it, is the whole session array
/// and the global one is no longer used. Measured on tmux 3.8: `set
/// 'update-environment[20]' X` leaves the session with `[20] X` only, and
/// `set -a update-environment FOO` with `[0] FOO`. The global array moves to
/// `session_array_globals` whole, keeping its keys, for `show -g`, a `-g`
/// write and the `-u` that puts it back.
fn set_session_array(
    app: &mut AppState,
    option: &str,
    value: &str,
    append: bool,
    only_if_unset: bool,
    quiet: bool,
) -> String {
    if only_if_unset && session_overrides(app, option) {
        return if quiet { String::new() } else { format!("ERROR: already set: {}", option) };
    }
    if let Err(error) = crate::server::option_catalog::validate_option_value(option, value) {
        return format!("ERROR: {}", error);
    }
    let base = option_base(option).to_string();
    if !session_overrides(app, &base) {
        let Some(array) = array_option_mut(app, &base) else {
            return format!("ERROR: invalid option: {}", option);
        };
        let global = std::mem::take(array);
        let text = app.user_set_options.contains(&base).then(|| global.joined());
        app.session_array_globals.insert(base.clone(), global);
        app.session_option_globals.insert(base, text);
    }
    match set_array_option(app, option, value, append) {
        Ok(()) => String::new(),
        Err(error) => format!("ERROR: {}", error),
    }
}

/// `set-option -u <session array option>[key]` without `-g`: one element of
/// the session's own array, or the whole of it, which puts the global array
/// back. Nothing to do when the session holds none, as tmux removes nothing
/// from a table that does not have the option.
fn unset_session_array(app: &mut AppState, option: &str) {
    let base = option_base(option).to_string();
    if !session_overrides(app, &base) {
        return;
    }
    match crate::option_array::parse_name(option) {
        Ok((_, Some(_))) => {
            let _ = unset_array_option(app, option);
        }
        Ok((_, None)) => {
            app.session_option_globals.remove(&base);
            let global = app.session_array_globals.remove(&base);
            let spec = crate::option_array::spec(&base);
            if let (Some(array), Some(spec)) = (array_option_mut(app, &base), spec) {
                *array = global.unwrap_or_else(|| OptionArray::with_default(spec));
            }
            array_option_changed(app, &base);
        }
        Err(_) => {}
    }
}

/// A `-g` write to a session array option while the session overrides it:
/// the change goes to the global array the session shadows, element by
/// element as on the global table itself.
fn write_shadowed_global_array(app: &mut AppState, option: &str, op: GlobalWrite) -> Result<(), String> {
    let (base, key) = crate::option_array::parse_name(option)?;
    let base = base.to_string();
    let spec = crate::option_array::spec(&base).ok_or_else(|| format!("invalid option: {}", option))?;
    if let GlobalWrite::OnlyIfUnset(_) = op {
        if app.user_set_options.contains(&base) {
            return Err(format!("already set: {}", option));
        }
    }
    let unset_whole = matches!(op, GlobalWrite::Unset) && key.is_none();
    let global = app
        .session_array_globals
        .entry(base.clone())
        .or_insert_with(|| OptionArray::with_default(spec));
    match op {
        GlobalWrite::Set(value) | GlobalWrite::OnlyIfUnset(value) => global.apply_set(key, value, false, spec),
        GlobalWrite::Append(value) => global.apply_set(key, value, true, spec),
        GlobalWrite::Unset => global.apply_unset(key, spec),
        GlobalWrite::Toggle => return Err(format!("empty value for '{}'", option)),
    }
    let text = global.joined();
    if unset_whole {
        app.user_set_options.remove(&base);
        app.session_option_globals.insert(base, None);
    } else {
        app.user_set_options.insert(base.clone());
        app.session_option_globals.insert(base, Some(text));
    }
    Ok(())
}

/// `set-option -u <session option>` without `-g`: drop the session's entry and
/// put the global it shadowed back. Nothing to do when the session has none,
/// exactly like tmux removing an entry its table does not hold.
pub(crate) fn unset_session_option(app: &mut AppState, option: &str) {
    if is_session_array_option(option) {
        unset_session_array(app, option);
        return;
    }
    let Some(global) = app.session_option_globals.remove(option) else { return };
    match global {
        Some(value) => {
            if apply_set_option(app, option, &value, true).is_err() {
                reset_option_to_default(app, option);
            }
        }
        // The global was the built in default; restore it without touching
        // the -o bookkeeping, which still describes the global table.
        None => {
            let was_set = app.user_set_options.contains(option);
            reset_option_to_default(app, option);
            if was_set {
                app.user_set_options.insert(option.to_string());
            }
        }
    }
}

/// A `-g` write to a session option while the session overrides it (#803).
pub(crate) enum GlobalWrite<'a> {
    Set(&'a str),
    Append(&'a str),
    Unset,
    Toggle,
    OnlyIfUnset(&'a str),
}

/// Apply a `-g` write to the shadowed global instead of the typed field the
/// session is using. Callers check [`session_overrides`] first; with no
/// session entry the ordinary global path runs unchanged.
pub(crate) fn write_shadowed_global(app: &mut AppState, option: &str, op: GlobalWrite) -> Result<(), String> {
    if is_session_array_option(option) {
        return write_shadowed_global_array(app, option, op);
    }
    let current = global_session_option_value(app, option);
    let new_value = match op {
        GlobalWrite::Unset => {
            app.session_option_globals.insert(option.to_string(), None);
            app.user_set_options.remove(option);
            return Ok(());
        }
        GlobalWrite::OnlyIfUnset(_) if app.user_set_options.contains(option) => {
            return Err(format!("already set: {}", option));
        }
        GlobalWrite::Set(value) | GlobalWrite::OnlyIfUnset(value) => value.to_string(),
        GlobalWrite::Append(value) => {
            crate::server::option_catalog::validate_option_append(option)?;
            crate::server::option_catalog::appended_value(option, &current, value)
        }
        GlobalWrite::Toggle => {
            if !is_boolean_option(option) {
                return Err(format!("empty value for '{}'", option));
            }
            toggled_value(option, &current)
        }
    };
    crate::server::option_catalog::validate_option_value(option, &new_value)?;
    app.session_option_globals
        .insert(option.to_string(), Some(canonical_global_value(option, &new_value)));
    app.user_set_options.insert(option.to_string());
    Ok(())
}

/// Divert a `-g` set request for an option the session overrides to the
/// shadowed global (see [`write_shadowed_global`]). Returns the request
/// untouched when there is nothing to divert, `None` once it is handled.
pub(crate) fn divert_shadowed_global_request(
    app: &mut AppState,
    req: crate::types::CtrlReq,
) -> Option<crate::types::CtrlReq> {
    use crate::types::CtrlReq;
    let option = match &req {
        CtrlReq::SetOption(option, _)
        | CtrlReq::SetOptionQuiet(option, _, _)
        | CtrlReq::SetOptionAppend(option, _)
        | CtrlReq::SetOptionUnset(option)
        | CtrlReq::SetOptionToggle(option)
        | CtrlReq::SetOptionOnlyIfUnset(option, _, _) => option.clone(),
        _ => return Some(req),
    };
    if !session_overrides(app, &option) {
        return Some(req);
    }
    match req {
        CtrlReq::SetOption(_, value) | CtrlReq::SetOptionQuiet(_, value, _) => {
            let _ = write_shadowed_global(app, &option, GlobalWrite::Set(&value));
        }
        CtrlReq::SetOptionAppend(_, value) => {
            let _ = write_shadowed_global(app, &option, GlobalWrite::Append(&value));
        }
        CtrlReq::SetOptionUnset(_) => {
            let _ = write_shadowed_global(app, &option, GlobalWrite::Unset);
        }
        CtrlReq::SetOptionToggle(_) => {
            let _ = write_shadowed_global(app, &option, GlobalWrite::Toggle);
        }
        CtrlReq::SetOptionOnlyIfUnset(_, value, resp) => {
            let reply = match write_shadowed_global(app, &option, GlobalWrite::OnlyIfUnset(&value)) {
                Ok(()) => String::new(),
                Err(error) => format!("ERROR: {}", error),
            };
            if let Some(resp) = resp {
                let _ = resp.send(reply);
            }
        }
        _ => unreachable!("filtered above"),
    }
    None
}

/// `show-options [-g] <session option>`: the global table's value with `-g`,
/// else the value the session uses, and whether the session inherits it.
pub(crate) fn session_option_query(app: &AppState, name: &str, global: bool) -> (String, bool) {
    if global {
        return (global_session_option_value(app, name), false);
    }
    (get_option_value(app, name), !session_overrides(app, name))
}

/// Rewrite a `show-options` listing (lines `name value`) for the table asked
/// for: with `global` every overridden session option shows its global value
/// instead; with `mark_inherited` every session option the session does not
/// hold gets tmux's `*` after its name (cmd-show-options.c:197). Lines for
/// other options pass through untouched.
pub(crate) fn scope_session_listing(app: &AppState, text: &str, global: bool, mark_inherited: bool) -> String {
    let mut out = String::with_capacity(text.len());
    // A session array the session overrides prints the global array's lines
    // once, in place of the session's own element lines.
    let mut arrays_done: Vec<&str> = Vec::new();
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let ending = &line[body.len()..];
        let (name, rest) = match body.split_once(' ') {
            Some((name, rest)) => (name, Some(rest)),
            None => (body, None),
        };
        if !is_session_option(name) {
            out.push_str(line);
            continue;
        }
        if global && is_session_array_option(name) && session_overrides(app, name) {
            let base = option_base(name);
            if !arrays_done.contains(&base) {
                arrays_done.push(base);
                out.push_str(&array_option_show_lines_scoped(app, base, false, true, false));
            }
            continue;
        }
        if global && session_overrides(app, name) {
            let value = global_session_option_value(app, name);
            out.push_str(&format!("{} {}{}", name, crate::util::quote_arg_if_needed(&value), ending));
            continue;
        }
        if mark_inherited && !global && !session_overrides(app, name) {
            match rest {
                Some(rest) => out.push_str(&format!("{}* {}{}", name, rest, ending)),
                None => out.push_str(&format!("{}*{}", name, ending)),
            }
            continue;
        }
        out.push_str(line);
    }
    out
}

/// Effective value of an option that is stored empty or not stored at all.
///
/// Several options live in `builtin_text_options` (or are simply left blank at startup)
/// and the code that consumes them substitutes a built-in when the entry is
/// missing. `show-options` has to report that built-in, otherwise it tells the
/// user an option is unset when the feature is demonstrably active, and
/// customize-mode shows a "default" the running session does not have.
fn effective_when_unset(name: &str) -> Option<&'static str> {
    Some(match name {
        // Consumed by the client renderer; missing means border_lines::DEFAULT.
        "pane-border-lines" => crate::border_lines::DEFAULT,
        "pane-border-indicators" => crate::pane_border::INDICATORS_DEFAULT,
        // Consumed at src/server/helpers.rs, a missing entry disables the gutter.
        "copy-mode-line-numbers" => "off",
        // crate::conpty_host: a missing entry is the inbox host.
        "conpty-host" => "inbox",
        // Read by the client from the frame (crate::clock_style); a missing
        // entry is psmux's default.
        "clock-mode-style" => crate::clock_style::DEFAULT_NAME,
        "copy-mode-line-number-style" => "fg=brightblack",
        "copy-mode-current-line-number-style" => "fg=yellow,bold",
        // tmux's defaults, options-table.c at 3.4 to 3.7b (#694).
        "copy-mode-match-style" => "bg=cyan,fg=black",
        "copy-mode-current-match-style" => "bg=magenta,fg=black",
        "copy-mode-mark-style" => "bg=red,fg=black",
        // tmux options-table.c:402 and :411 (#846). Stored as text in
        // builtin_text_options; a missing entry is the tmux default.
        "extended-keys" => "off",
        // tmux options-table.c:440, `default_num = 1`.
        "get-clipboard" => "buffer",
        "extended-keys-format" => "xterm",
        // tmux options-table.c:439, INPUT_BUF_DEFAULT_SIZE. Stored as text in
        // builtin_text_options like extended-keys; the parsers read the number.
        "input-buffer-size" => "1048576",
        // tmux server_client_get_key_table: unset or empty is root.
        "key-table" => "root",
        // TERM handed to panes when default-terminal was never set.
        "default-terminal" => "xterm-256color",
        // The pane borders are the exception to the `default` rule below. tmux
        // gives them a real default style in options-table.c (:1605
        // `fg=themelightgrey`, :1540 `themegreen`) and `show -g` prints that
        // style, not the word `default`. psmux renders the same pair from
        // client::pane_border_default_style, so reporting `default` here
        // claimed a terminal default foreground the border never had, and the
        // option catalog copied that claim into the value `-u` restores (#626).
        "pane-border-style" => "fg=brightblack",
        "pane-active-border-style" => "fg=green",
        // tmux reports `default` for a style that has not been overridden.
        "status-style" | "status-left-style" | "status-right-style"
        | "message-style" | "message-command-style" | "mode-style"
        | "pane-border-hover-style" | "window-status-style"
        | "window-status-current-style" | "window-status-activity-style"
        | "window-status-bell-style" | "window-status-last-style" => "default",
        _ => return None,
    })
}

/// Get a single option's value by name (for `show-options -v name`).
pub(crate) fn get_option_value(app: &AppState, name: &str) -> String {
    // `status-left[0]` reads status-left (option_catalog::read_name).
    let name = crate::server::option_catalog::read_name(name);
    let value = match name {
        "prefix" => crate::config::format_option_key(&app.prefix_key),
        "prefix2" => crate::config::format_option_key(&app.prefix2_key),
        "base-index" => app.window_base_index.to_string(),
        "pane-base-index" => app.pane_base_index.to_string(),
        "escape-time" => app.escape_time_ms.to_string(),
        "mouse" => if app.mouse_enabled { "on".into() } else { "off".into() },
        "bold-is-bright" => if app.bold_is_bright { "on".into() } else { "off".into() },
        "sixel" => app.sixel.as_str().into(),
        "scroll-enter-copy-mode" => if app.scroll_enter_copy_mode { "on".into() } else { "off".into() },
        "mouse-drag-enter-copy-mode" => if app.mouse_drag_enter_copy_mode { "on".into() } else { "off".into() },
        "ctrl-wheel-zoom" => if app.ctrl_wheel_zoom { "on".into() } else { "off".into() },
        "pwsh-mouse-selection" => if app.pwsh_mouse_selection { "on".into() } else { "off".into() },
        "mouse-selection" => if app.mouse_selection { "on".into() } else { "off".into() },
        "mouse-selection-force" => if app.mouse_selection_force { "on".into() } else { "off".into() },
        "paste-detection" => if app.paste_detection { "on".into() } else { "off".into() },
        "choose-tree-preview" => if app.choose_tree_preview { "on".into() } else { "off".into() },
        "status" => {
            if !app.status_visible { "off".into() }
            else if app.status_lines >= 2 { app.status_lines.to_string() }
            else { "on".into() }
        }
        "status-position" => app.status_position.clone(),
        "status-left" => app.status_left.clone(),
        "status-right" => app.status_right.clone(),
        "history-limit" => app.history_limit.to_string(),
        "display-time" => app.display_time_ms.to_string(),
        "display-panes-time" => app.display_panes_time_ms.to_string(),
        "mode-keys" => app.mode_keys.clone(),
        "focus-events" => if app.focus_events { "on".into() } else { "off".into() },
        "renumber-windows" => if app.renumber_windows { "on".into() } else { "off".into() },
        "automatic-rename" => if app.automatic_rename { "on".into() } else { "off".into() },
        "allow-rename" => if app.allow_rename { "on".into() } else { "off".into() },
        "allow-set-title" => if app.allow_set_title { "on".into() } else { "off".into() },
        "monitor-activity" => if app.monitor_activity { "on".into() } else { "off".into() },
        "visual-activity" => if app.visual_activity { "on".into() } else { "off".into() },
        "aggressive-resize" => if app.aggressive_resize { "on".into() } else { "off".into() },
        "synchronize-panes" => if app.sync_input { "on".into() } else { "off".into() },
        "remain-on-exit" => app.remain_on_exit.as_str().into(),
        "destroy-unattached" => if app.destroy_unattached { "on".into() } else { "off".into() },
        "exit-empty" => if app.exit_empty { "on".into() } else { "off".into() },
        // #798: the mode this server runs in; a per session server is one.
        "server-mode" => crate::server::shared::RUNNING_PER_SESSION.into(),
        "set-titles" => if app.set_titles { "on".into() } else { "off".into() },
        // Report the format that actually drives the host title. An empty stored
        // value means "use the built-in", so report the built-in, not a blank.
        "set-titles-string" => if app.set_titles_string.is_empty() {
            "#S:#I:#W".to_string()
        } else {
            app.set_titles_string.clone()
        },
        // repeat-time had no arm at all, so `show-options -v repeat-time`
        // returned an empty string even though the option works.
        "repeat-time" => app.repeat_time_ms.to_string(),
        // Reports what the server process is ACTUALLY running at, which is not
        // always what a config file asked for: PSMUX_PRIORITY outranks the
        // option, and the startup resolve stores the winner here (#608).
        "priority" => app.priority.clone(),
        "prediction-dimming" => if app.prediction_dimming { "on".into() } else { "off".into() },
        "allow-predictions" => if app.allow_predictions { "on".into() } else { "off".into() },
        // env-shim had no arm, so `show-options -gv env-shim` printed nothing.
        "env-shim" => if app.env_shim { "on".into() } else { "off".into() },
        "cursor-style" => std::env::var("PSMUX_CURSOR_STYLE").unwrap_or_else(|_| "default".to_string()),
        "cursor-blink" => if crate::rendering::cursor_blink_option()
            .unwrap_or(crate::rendering::CURSOR_BLINK_DEFAULT_BLINKS) { "on".into() } else { "off".into() },
        "default-shell" | "default-command" => {
            if app.default_shell.is_empty() {
                crate::pane::cached_shell().unwrap_or("pwsh.exe").to_string()
            } else {
                app.default_shell.clone()
            }
        }
        "default-terminal" => app.environment.get("TERM").cloned().unwrap_or_default(),
        "word-separators" => app.word_separators.clone(),
        "default-size" => app.default_size.clone(),
        "pane-border-style" => app.pane_border_style.clone(),
        "pane-active-border-style" => app.pane_active_border_style.clone(),
        "pane-border-hover-style" => app.pane_border_hover_style.clone(),
        "status-style" => app.status_style.clone(),
        "status-bg" => app.status_bg.clone(),
        "status-fg" => app.status_fg.clone(),
        "window-status-format" => app.window_status_format.clone(),
        "window-status-current-format" => app.window_status_current_format.clone(),
        "window-status-separator" => app.window_status_separator.clone(),
        "window-status-style" => app.window_status_style.clone(),
        "window-status-current-style" => app.window_status_current_style.clone(),
        "window-status-activity-style" => app.window_status_activity_style.clone(),
        "window-status-bell-style" => app.window_status_bell_style.clone(),
        "window-status-last-style" => app.window_status_last_style.clone(),
        "message-style" => app.message_style.clone(),
        "message-command-style" => app.message_command_style.clone(),
        "mode-style" => app.mode_style.clone(),
        "status-left-style" => app.status_left_style.clone(),
        "status-right-style" => app.status_right_style.clone(),
        "status-interval" => app.status_interval.to_string(),
        "status-justify" => app.status_justify.clone(),
        "bell-action" => app.bell_action.clone(),
        "visual-bell" => if app.visual_bell { "on".into() } else { "off".into() },
        "monitor-silence" => app.monitor_silence.to_string(),
        "activity-action" => app.activity_action.clone(),
        "silence-action" => app.silence_action.clone(),
        "status-left-length" => app.status_left_length.to_string(),
        "status-right-length" => app.status_right_length.to_string(),
        "window-size" => app.window_size.clone(),
        "allow-passthrough" => app.allow_passthrough.clone(),
        "copy-command" => app.copy_command.clone(),
        "set-clipboard" => app.set_clipboard.clone(),
        "main-pane-width" => app.main_pane_width.clone(),
        "main-pane-height" => app.main_pane_height.clone(),
        // tmux options-table.c default "0" (the main pane decides).
        "other-pane-width" | "other-pane-height" => app.builtin_text_options.get(name).cloned().unwrap_or_else(|| "0".to_string()),
        n if is_stored_array_option(n) => array_option_value(app, n),
        n if crate::command_alias::is_alias_option(n) => {
            crate::command_alias::read(&app.command_aliases).value(n)
        }
        "warm" => if app.warm_enabled { "on".into() } else { "off".into() },
        "warm-pool-size" => app.warm_pane.target.to_string(),
        "alternate-screen" => if app.allow_alternate_screen { "on".into() } else { "off".into() },
        "program-status" => if app.program_status { "on".into() } else { "off".into() },
        "claude-code-fix-tty" => if app.claude_code_fix_tty { "on".into() } else { "off".into() },
        "claude-code-force-interactive" => if app.claude_code_force_interactive { "on".into() } else { "off".into() },
        "session-group" => app.session_group.clone().unwrap_or_default(),
        // Stored as text in builtin_text_options. An empty value is a real one (the
        // dead pane gets no text), so only a missing entry is tmux's default
        // (options-table.c:1713); the empty check below must not see it.
        "remain-on-exit-format" => {
            return app
                .builtin_text_options
                .get(name)
                .cloned()
                .unwrap_or_else(|| crate::server::option_catalog::REMAIN_ON_EXIT_FORMAT_DEFAULT.to_string());
        }
        "scroll-on-clear" => {
            return app.builtin_text_options.get(name).cloned().unwrap_or_else(|| "on".to_string());
        }
        "cursor-colour" => {
            return app.builtin_text_options.get(name).cloned().unwrap_or_default();
        }
        _ => {
            // A built in option kept as text, a @user option, then the
            // environment.
            app.builtin_text_options.get(name)
                .or_else(|| app.session_user_options.get(name))
                .or_else(|| app.global_session_user_options.get(name))
                .cloned()
                .or_else(|| app.environment.get(name).cloned())
                .or_else(|| app.env_scopes.hidden_value(name))
                .unwrap_or_default()
        }
    };

    // An empty result means "never set". Report what the feature will actually
    // use so `show-options` and customize-mode agree with the running session.
    if value.is_empty() {
        if let Some(effective) = effective_when_unset(name) {
            return effective.to_string();
        }
    }
    value
}

pub(crate) fn get_window_option_value(app: &AppState, name: &str) -> String {
    get_window_option_value_for(app, name, None)
}

/// Window-scoped option lookup that honours per-window overrides.
///
/// `target_window` selects which window to read from (e.g. for
/// `show-options -w -v automatic-rename -t SESSION:N`).  `None` means
/// "active window", which matches what tmux does when `-t` is omitted.
///
/// Currently only `automatic-rename` has a real per-window override
/// (driven by `Window::manual_rename`, which is set when the window is
/// created with `-n NAME` or renamed via `rename-window`).  Other
/// window options fall through to the global value — they don't have
/// per-window storage in psmux today and tmux also defaults to the
/// global value when no window-local override is set.
///
/// See psmux issue #266: prior to this helper, `show-options -w
/// automatic-rename` always returned the global value, so windows
/// born with `-n NAME` (which correctly set `manual_rename = true`)
/// still reported `automatic-rename on`, even though the rename loop
/// was correctly skipping them.  The bug was reporting-only on those
/// windows, but the spec violation could mislead user scripts that
/// branched on the option value.
pub(crate) fn get_window_option_value_for(
    app: &AppState,
    name: &str,
    target_window: Option<usize>,
) -> String {
    if name.starts_with('@') {
        // tmux answers `show -w @k` from the window's own table only
        // (options_get_only): nothing when the window does not store it.
        let idx = target_window.unwrap_or(app.active_idx);
        return window_local_option(app, idx, name).unwrap_or("").to_string();
    }
    if !is_window_option(name) && !is_window_local_only(name) {
        return String::new();
    }
    let idx = target_window.unwrap_or(app.active_idx);
    // #648: the window's own entry outranks everything below it.
    if let Some(value) = window_local_option(app, idx, name) {
        return value.to_string();
    }
    if name == "automatic-rename" {
        if let Some(w) = app.windows.get(idx) {
            if w.manual_rename {
                return "off".into();
            }
        }
    }
    if name == "window-size" {
        if let Some(value) = app.windows.get(idx).and_then(|window| window.window_size.as_ref()) {
            return value.clone();
        }
    }
    get_option_value(app, name)
}

/// True when window `idx` takes `name` from the global store rather than from
/// its own table. Drives the `*` marker `show-options -A` puts on an inherited
/// entry (cmd-show-options.c: `if (o->owner != oo) ... "*"`).
pub(crate) fn window_option_is_inherited(app: &AppState, idx: usize, name: &str) -> bool {
    if window_local_option(app, idx, name).is_some() {
        return false;
    }
    // The two options that were per window BEFORE #648 gave windows a real
    // table are still window-local when their dedicated field is set.
    match name {
        "automatic-rename" => !app.windows.get(idx).is_some_and(|w| w.manual_rename),
        "window-size" => !app.windows.get(idx).is_some_and(|w| w.window_size.is_some()),
        _ => true,
    }
}

/// Which table one `show-options` window listing reads, and whether it answers
/// tmux's `-A` inheritance question.
///
/// tmux picks the table from the flags in `options_scope_from_flags`
/// (options.c:1086-1099): `-w` is `wl->window->options`, `-wg` is
/// `global_w_options`. `cmd_show_options_all` (cmd-show-options.c:241-290)
/// then walks the options table and, for each entry, calls
/// `options_get_only(oo, name)`: an entry the chosen table does not own is
/// SKIPPED unless `-A` was given, and with `-A` it is fetched from the parent
/// and printed with a `*`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum WindowListing {
    /// `show-options -w`: only the values that window itself stores.
    Local,
    /// `show-options -wA`: the window's own values plain, every inherited one
    /// marked with `*`, merged into ONE list.
    LocalAndInherited,
    /// `show-options -wg`: the global window table, which owns every entry, so
    /// nothing is ever skipped and nothing is ever marked.
    Global,
}

/// Body of `show-options -w [-A] [-g]` for one window.
///
/// Before #655 this always printed the RESOLVED view (every window option with
/// the value that window would use) and `-A` only added the marker, so a window
/// with one override reported all sixteen names and a window with none reported
/// sixteen names tmux prints nothing for. The listing now follows
/// `cmd_show_options_all`; the RESOLVED view a caller that probes window scope
/// for a session wide option depends on (#321) is still reachable, through the
/// `-v <name>` query (unchanged) and through `-wg`, which prints the whole
/// window table the way tmux's own `-wg` does.
pub(crate) fn render_window_options_for(
    app: &AppState,
    target_window: Option<usize>,
    listing: WindowListing,
) -> String {
    let idx = target_window.unwrap_or(app.active_idx);
    let mut output = String::new();
    for name in listed_window_options(app, idx, listing == WindowListing::Global) {
        if listing == WindowListing::Global {
            output.push_str(&format!("{} {}\n", name, get_option_value(app, name)));
            continue;
        }
        let inherited = window_option_is_inherited(app, idx, name);
        if inherited && listing == WindowListing::Local {
            continue;
        }
        output.push_str(&format!(
            "{}{} {}\n",
            name,
            if inherited { "*" } else { "" },
            get_window_option_value_for(app, name, Some(idx)),
        ));
    }
    // User options after the table ones, sorted by name like tmux's option
    // tree: the global window table's for `-wg`, the window's own for `-w`.
    let sorted = |map: &std::collections::HashMap<String, String>| {
        let mut entries: Vec<(String, String)> = map
            .iter()
            .filter(|(name, _)| name.starts_with('@'))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        entries.sort();
        entries
    };
    let push = |output: &mut String, name: &str, marker: &str, value: &str| {
        output.push_str(&format!("{}{} {}\n", name, marker, crate::util::quote_arg_if_needed(value)));
    };
    if listing == WindowListing::Global {
        for (name, value) in sorted(&app.global_window_user_options) {
            push(&mut output, &name, "", &value);
        }
        return output;
    }
    // `-A` adds nothing here: tmux's cmd_show_options_all walks the table
    // entries for inheritance and then only the chosen table's OWN user
    // options (measured on 3.4: `set -gw @w x; show -wA` prints no @w line).
    if let Some(window) = app.windows.get(idx) {
        for (name, value) in sorted(&window.window_options) {
            push(&mut output, &name, "", &value);
        }
    }
    output
}

/// The global window table listing, which is what a caller with no window in
/// hand wants (`show-options -wg`, the option default audits).
pub(crate) fn render_window_options(app: &AppState) -> String {
    render_window_options_for(app, None, WindowListing::Global)
}

/// Returns `true` if the given option name is a boolean (on/off) option.
/// Used by set-option toggle logic (tmux parity: `set <option>` without a
/// value toggles boolean options).
pub(crate) fn is_boolean_option(name: &str) -> bool {
    matches!(
        name,
        "mouse"
            | "bold-is-bright"
            // Also takes auto, which a toggle leaves alone (toggled_value).
            | "sixel"
            | "scroll-enter-copy-mode"
            | "mouse-drag-enter-copy-mode"
            | "ctrl-wheel-zoom"
            | "pwsh-mouse-selection"
            | "mouse-selection"
            | "mouse-selection-force"
            | "paste-detection"
            | "choose-tree-preview"
            | "focus-events"
            | "renumber-windows"
            | "automatic-rename"
            | "allow-rename"
            | "allow-set-title"
            | "monitor-activity"
            | "visual-activity"
            | "synchronize-panes"
            | "remain-on-exit"
            | "scroll-on-clear"
            | "destroy-unattached"
            | "exit-empty"
            | "set-titles"
            | "aggressive-resize"
            | "visual-bell"
            | "prediction-dimming"
            | "allow-predictions"
            | "env-shim"
            | "cursor-blink"
            | "warm"
            | "alternate-screen"
            | "program-status"
            | "claude-code-fix-tty"
            | "claude-code-force-interactive"
            | "status"
    )
}

/// How a `set-option` that names an option but supplies **no value** must be
/// handled (issue #535). tmux 3.4 splits this case in two:
///
/// * boolean/flag options toggle silently and exit 0 (`set -g mouse` flips
///   on<->off). psmux already did this for config-file lines (#278);
/// * every other option is an error: `empty value` on stderr, exit 1.
///
/// `-q` deliberately does **not** enter into it. Both psmux's own CLI help and
/// tmux's manual scope `-q` to "errors about unknown or ambiguous options";
/// verified against tmux 3.4, where `set -gq @foo` still fails with
/// `empty value`. Callers must route the no-value case through here rather
/// than dropping it, which is what let #535 pass silently with exit 0.
pub(crate) fn missing_value_toggles(option: &str) -> bool {
    is_boolean_option(option)
}

/// Toggle a boolean option: read current value and flip it.
/// Returns `true` if the option was toggled, `false` if not a boolean option.
pub(crate) fn toggle_option(app: &mut AppState, option: &str) -> bool {
    if !is_boolean_option(option) {
        return false;
    }
    let new_value = toggled_value(option, &get_option_value(app, option));
    apply_set_option(app, option, &new_value, false).is_ok()
}

/// What `set <option>` with no value writes over `current`. A flag flips.
/// `remain-on-exit` and `sixel` are CHOICEs in tmux's sense, and tmux
/// toggles a choice only between its first two values (options.c:1263-1266,
/// options_from_string_choice): `off` and `on` swap, while remain-on-exit's
/// `failed`, `key` and `failed-key` and sixel's `auto` stay where they are.
pub(crate) fn toggled_value(option: &str, current: &str) -> String {
    if option == "remain-on-exit" {
        if let Some(remain) = crate::types::RemainOnExit::parse(current) {
            return remain.toggled().as_str().to_string();
        }
    }
    if option == "sixel" && current == "auto" {
        return current.to_string();
    }
    if matches!(current, "on" | "true" | "1" | "yes") { "off" } else { "on" }.to_string()
}

/// Restore one option to the value a freshly started server reports for it,
/// which is what `set-option -u` means (#619 follow up).
///
/// tmux does this in one place, `options_remove_or_default` (options.c ~1457):
///
/// ```c
/// if (o->tableentry != NULL &&
///     (oo == global_options || oo == global_s_options || oo == global_w_options))
///         options_default(oo, o->tableentry);
/// else
///         options_remove(o);
/// ```
///
/// so at a global scope a table option goes back to its options table default
/// and only a **user** option, which carries no table entry, is removed
/// outright.
///
/// psmux had no such single place. The unset was open coded three times and
/// each copy was wrong in its own way:
///
/// * the server request loop carried a hand written per option restore table of
///   about thirty arms with a `_ => {}` catch all, so every option it had never
///   heard of simply kept its value: `set -s default-terminal xterm-256color`
///   followed by `set -su default-terminal` still read `xterm-256color`, and
///   `status-left` was restored to `psmux:#I` where a fresh server reports
///   `[#S] `;
/// * the config parser wrote an EMPTY value instead of a default, so
///   `set -gu escape-time` in a config file left the old number where the CLI
///   restored 500;
/// * the plugin drain loop only erased the explicit set mark and never touched
///   the value at all.
///
/// `OPTION_CATALOG` already carries a default for every option it lists, and
/// `tests-rs/test_option_default_parity.rs` pins each of those defaults to a
/// freshly constructed `AppState`, so the catalog IS the options table psmux
/// was missing. Restoring through it means the table is written once, and the
/// parity test keeps it honest.
pub(crate) fn reset_option_to_default(app: &mut AppState, option: &str) {
    let key = option.trim();
    if key.is_empty() {
        return;
    }

    // Forget that the user ever set it, so a following `-o` sees an unset
    // option and applies (#619). tmux gets this for free because `-o` is
    // judged by `options_get_only`, which the unset has already cleared.
    app.user_set_options.remove(key);

    // A `@user` option has no table entry, so tmux takes the `options_remove`
    // branch: the key goes away rather than falling back to a default that
    // does not exist. `-o` tests user options by key presence, so an entry
    // left holding "" would read as set for ever.
    if key.starts_with('@') {
        app.global_session_user_options.remove(key);
        return;
    }

    // An ARRAY element, which is removed, or the whole array, which gets its
    // default back (options.c options_remove_or_default).
    if crate::command_alias::is_alias_option(key) {
        let _ = crate::command_alias::write(&app.command_aliases).unset(key);
        return;
    }
    if is_stored_array_option(key) {
        let _ = unset_array_option(app, key);
        return;
    }

    // Drop any stored override first. Options whose default is represented by
    // a missing entry are fully restored by removal; applying their catalog
    // default would turn an unset option back into an explicit override.
    app.builtin_text_options.remove(key);
    if key == "extended-keys" {
        vt100::set_extended_keys_option(0);
    }
    if key == "input-buffer-size" {
        vt100::set_input_buffer_size(vt100::DEFAULT_INPUT_BUFFER_SIZE);
    }
    if key == crate::scroll_on_clear::OPTION {
        app.scroll_on_clear.changed();
    }
    if key == crate::cursor_colour::OPTION {
        app.cursor_colour.changed();
    }
    if matches!(
        key,
        "window-style" | "window-active-style" | "pane-border-indicators"
            | "extended-keys" | "extended-keys-format" | "remain-on-exit-format"
            | "input-buffer-size" | "scroll-on-clear" | "cursor-colour"
            | "clock-mode-style"
    ) {
        return;
    }

    if let Some(default) = crate::server::option_catalog::default_for(key) {
        let _ = apply_set_option(app, key, default, true);
    }
}

/// The `extended-keys` value as tmux's choice index (options-table.c:102):
/// off 0, on 1, always 2.  Anything else reads as off.
pub(crate) fn extended_keys_option_number(value: &str) -> u8 {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "1" => 1,
        "always" | "2" => 2,
        _ => 0,
    }
}

/// The `extended-keys-format` option as tmux's choice index
/// (options-table.c:105): csi-u 0, xterm 1, which is the default.
pub(crate) fn extended_keys_format_is_xterm(app: &AppState) -> bool {
    get_option_value(app, "extended-keys-format").trim() != "csi-u"
}

/// Apply a set-option command. If `quiet` is true, unknown options are silently ignored.
pub(crate) fn apply_set_option(
    app: &mut AppState,
    option: &str,
    value: &str,
    _quiet: bool,
) -> Result<(), String> {
    crate::server::option_catalog::validate_option_value(option, value)?;
    match option {
        // #798: fixed when the server starts, see server/shared.
        "server-mode" => return crate::server::shared::set_on_running_per_session_server(value),
        "status-left" => { app.status_left = value.to_string(); }
        "status-right" => { app.status_right = value.to_string(); }
        "status-left-length" => {
            if let Ok(n) = value.parse::<usize>() { app.status_left_length = n; }
        }
        "status-right-length" => {
            if let Ok(n) = value.parse::<usize>() { app.status_right_length = n; }
        }
        "base-index" => {
            if let Ok(idx) = value.parse::<usize>() {
                app.rebase_window_indices(idx);
                app.window_base_index = idx;
            }
        }
        "pane-base-index" => {
            if let Ok(idx) = value.parse::<usize>() {
                app.pane_base_index = idx;
            }
        }
        // codepoint-widths, status-format, terminal-overrides,
        // update-environment and their elements (`status-format[N]`), as for
        // any array option.
        name if is_stored_array_option(name) => {
            set_array_option(app, name, value, false)?;
        }
        "mouse" => { app.mouse_enabled = value == "on" || value == "true" || value == "1" || value == "yes"; }
        "bold-is-bright" => {
            app.bold_is_bright = matches!(value, "on" | "true" | "1" | "yes");
            crate::platform::set_bold_is_bright(app.bold_is_bright);
        }
        // Field write plus the platform call in one arm, the bold-is-bright
        // shape, so every set path (config file, CLI, in-TUI prompt, control
        // mode) applies to the live server process without its own hook.
        // An unusable value is refused rather than stored, so the class and
        // the reported option both stay where they were (#608).
        "priority" => {
            if crate::platform::normalize_priority(value).is_some() {
                app.priority = crate::platform::resolve_priority(Some(value), false);
                crate::platform::set_process_priority(&app.priority);
            }
        }
        "sixel" => {
            if let Some(mode) = crate::types::SixelMode::parse(value) {
                app.sixel = mode;
            }
        }
        "scroll-enter-copy-mode" => { app.scroll_enter_copy_mode = matches!(value, "on" | "true" | "1" | "yes"); }
        "mouse-drag-enter-copy-mode" => { app.mouse_drag_enter_copy_mode = matches!(value, "on" | "true" | "1" | "yes"); }
        "ctrl-wheel-zoom" => { app.ctrl_wheel_zoom = matches!(value, "on" | "true" | "1" | "yes"); }
        "pwsh-mouse-selection" => { app.pwsh_mouse_selection = matches!(value, "on" | "true" | "1" | "yes"); }
        "mouse-selection" => { app.mouse_selection = matches!(value, "on" | "true" | "1" | "yes"); }
        "mouse-selection-force" => { app.mouse_selection_force = matches!(value, "on" | "true" | "1" | "yes"); }
        "paste-detection" => { app.paste_detection = matches!(value, "on" | "true" | "1" | "yes"); }
        "choose-tree-preview" => { app.choose_tree_preview = matches!(value, "on" | "true" | "1" | "yes"); }
        // validate_option_value above already refused a bad key with tmux's
        // "bad key: X" (options.c:1305), so the parse cannot fail here.
        "prefix" => {
            if let Ok(key) = crate::config::parse_option_key(value, false) {
                app.prefix_key = key;
                crate::config::ensure_prefix_self_binding(app);
            }
        }
        "prefix2" => {
            if value.is_empty() {
                app.prefix2_key = None;
            } else if let Ok(key) = crate::config::parse_option_key(value, false) {
                app.prefix2_key = key;
            }
        }
        "escape-time" => {
            if let Ok(ms) = value.parse::<u64>() {
                app.escape_time_ms = ms;
            }
        }
        "history-limit" => {
            if let Ok(limit) = value.parse::<usize>() {
                app.history_limit = limit;
                // Warm pane reconciliation is handled centrally by
                // warm_pane_sync::for_option_change once the caller
                // runs apply_set_option here — see #271.
            }
        }
        "alternate-screen" => {
            app.allow_alternate_screen = matches!(value, "on" | "true" | "1" | "yes");
            // The flag is enforced inside the vt100 parser of each
            // pane.  warm_pane_sync::for_option_change patches the
            // existing warm pane's parser and walks live panes so the
            // change takes effect immediately (psmux issue #88).
        }
        "program-status" => {
            crate::program_status::set_enabled(app, matches!(value, "on" | "true" | "1" | "yes"));
        }
        "display-time" => {
            if let Ok(ms) = value.parse::<u64>() {
                app.display_time_ms = ms;
            }
        }
        "display-panes-time" => {
            if let Ok(ms) = value.parse::<u64>() {
                app.display_panes_time_ms = ms;
            }
        }
        "repeat-time" => {
            // Bounded like tmux (options-table.c: minimum 0, maximum
            // 2000000 ms). An out of range value is refused rather than
            // stored, so the command prompt and TCP routes cannot install a
            // repeat window the CLI guard would have rejected (#606).
            if let Ok(ms) = value.parse::<i64>() {
                if (0..=REPEAT_TIME_MAX_MS).contains(&ms) {
                    app.repeat_time_ms = ms as u64;
                }
            }
        }
        "mode-keys" => { app.mode_keys = value.to_string(); }
        "status" => {
            // Handle numeric values for multi-line status bar (tmux 3.2+)
            if let Ok(n) = value.parse::<usize>() {
                if n >= 2 {
                    app.status_visible = true;
                    app.status_lines = n;
                } else if n == 1 {
                    app.status_visible = true;
                    app.status_lines = 1;
                } else {
                    app.status_visible = false;
                    app.status_lines = 1;
                }
            } else {
                app.status_visible = matches!(value, "on" | "true");
                app.status_lines = 1;
            }
        }
        "status-position" => { app.status_position = value.to_string(); }
        "status-style" => { app.status_style = value.to_string(); }
        // Colour options of their own, as in tmux (options-table.c:1014-1028
        // at 3.8): kept in the form show prints, and laid over status-style
        // only when the line is drawn (helpers::status_line_style), so
        // status-style itself is left as it is. They used to be written into
        // status-style's bg= and fg= here, which `-u` could not undo and a
        // later status-style replaced, and the config file never reached.
        "status-bg" | "status-fg" => {
            let colour = crate::style::option_colour_name(value)
                .ok_or_else(|| format!("bad colour: {}", value))?;
            if option == "status-bg" {
                app.status_bg = colour;
            } else {
                app.status_fg = colour;
            }
        }
        "focus-events" => { app.focus_events = matches!(value, "on" | "true" | "1" | "yes"); }
        "renumber-windows" => { app.renumber_windows = matches!(value, "on" | "true" | "1" | "yes"); }
        "remain-on-exit" => {
            if let Some(remain) = crate::types::RemainOnExit::parse(value) {
                app.remain_on_exit = remain;
            }
        }
        "remain-on-exit-format" => {
            app.builtin_text_options.insert(option.to_string(), value.to_string());
        }
        "scroll-on-clear" => {
            app.builtin_text_options.insert(option.to_string(), value.to_string());
            app.scroll_on_clear.changed();
        }
        "cursor-colour" => {
            crate::cursor_colour::validate(value)?;
            app.builtin_text_options.insert(option.to_string(), value.to_string());
            app.cursor_colour.changed();
        }
        "destroy-unattached" => { app.destroy_unattached = matches!(value, "on" | "true" | "1" | "yes"); }
        "exit-empty" => {
            app.exit_empty = matches!(value, "on" | "true" | "1" | "yes");
            crate::server::sync_held_marker(app);
        }
        "set-titles" => { app.set_titles = matches!(value, "on" | "true" | "1" | "yes"); }
        "set-titles-string" => { app.set_titles_string = value.to_string(); }
        "default-command" | "default-shell" => {
            // Strip surrounding quotes only when the entire value is wrapped
            // in matching quotes.  This handles `"C:/Program Files/..."` but
            // preserves `"C:/Program Files/..." --login` (quoted path + args).
            let v = value.trim();
            let stripped = if (v.starts_with('"') && v.ends_with('"'))
                || (v.starts_with('\'') && v.ends_with('\''))
            {
                &v[1..v.len() - 1]
            } else {
                v
            };
            app.default_shell = stripped.to_string();
        }
        "word-separators" => { app.word_separators = value.to_string(); }
        "default-size" => { app.default_size = value.to_string(); }
        "aggressive-resize" => { app.aggressive_resize = matches!(value, "on" | "true" | "1" | "yes"); }
        "monitor-activity" => { app.monitor_activity = matches!(value, "on" | "true" | "1" | "yes"); }
        "visual-activity" => { app.visual_activity = matches!(value, "on" | "true" | "1" | "yes"); }
        "synchronize-panes" => { app.sync_input = matches!(value, "on" | "true" | "1" | "yes"); }
        "automatic-rename" => {
            app.automatic_rename = matches!(value, "on" | "true" | "1" | "yes");
            // When user explicitly enables automatic-rename, clear manual_rename
            // on the active window so auto-rename can take effect again.
            if app.automatic_rename {
                if let Some(w) = app.windows.get_mut(app.active_idx) {
                    w.manual_rename = false;
                }
            }
        }
        "allow-rename" => { app.allow_rename = matches!(value, "on" | "true" | "1" | "yes"); }
        "allow-set-title" => { app.allow_set_title = matches!(value, "on" | "true" | "1" | "yes"); }
        "activity-action" => { app.activity_action = value.to_string(); }
        "silence-action" => { app.silence_action = value.to_string(); }
        "bell-action" => { app.bell_action = value.to_string(); }
        "visual-bell" => { app.visual_bell = matches!(value, "on" | "true" | "1" | "yes"); }
        "monitor-silence" => {
            if let Ok(n) = value.parse::<u64>() { app.monitor_silence = n; }
        }
        "prediction-dimming" | "dim-predictions" => {
            app.prediction_dimming = !matches!(value, "off" | "false" | "0");
        }
        "allow-predictions" => {
            app.allow_predictions = matches!(value, "on" | "true" | "1" | "yes");
        }
        // A runtime `set -g env-shim off` was stored as a plain option and
        // never reached app.env_shim, so new windows kept the shim.
        "env-shim" => {
            app.env_shim = matches!(value, "on" | "true" | "1" | "yes");
        }
        "cursor-style" => { std::env::set_var("PSMUX_CURSOR_STYLE", value); }
        "cursor-blink" => {
            // Stored only; see the same arm in config.rs for why the DEC
            // private mode 12 write that used to live here was removed.
            let on = matches!(value, "on"|"true"|"1");
            std::env::set_var("PSMUX_CURSOR_BLINK", if on { "1" } else { "0" });
        }
        "pane-border-style" => { app.pane_border_style = value.to_string(); }
        "pane-active-border-style" => { app.pane_active_border_style = value.to_string(); }
        "pane-border-hover-style" => { app.pane_border_hover_style = value.to_string(); }
        "window-status-format" => { app.window_status_format = value.to_string(); }
        "window-status-current-format" => { app.window_status_current_format = value.to_string(); }
        "window-status-separator" => { app.window_status_separator = value.to_string(); }
        "window-status-style" => { app.window_status_style = value.to_string(); }
        "window-status-current-style" => { app.window_status_current_style = value.to_string(); }
        "window-status-activity-style" => { app.window_status_activity_style = value.to_string(); }
        "window-status-bell-style" => { app.window_status_bell_style = value.to_string(); }
        "window-status-last-style" => { app.window_status_last_style = value.to_string(); }
        "mode-style" => { app.mode_style = value.to_string(); }
        "message-style" => { app.message_style = value.to_string(); }
        "message-command-style" => { app.message_command_style = value.to_string(); }
        "status-left-style" => { app.status_left_style = value.to_string(); }
        "status-right-style" => { app.status_right_style = value.to_string(); }
        "status-justify" => { app.status_justify = value.to_string(); }
        "status-interval" => {
            if let Ok(n) = value.parse::<u64>() { app.status_interval = n; }
        }
        "main-pane-width" => {
            if let Some(n) = parse_main_pane_size(value) { app.main_pane_width = n; }
        }
        "main-pane-height" => {
            if let Some(n) = parse_main_pane_size(value) { app.main_pane_height = n; }
        }
        "window-size" => { app.window_size = value.to_string(); }
        "allow-passthrough" => {
            app.allow_passthrough = value.to_string();
            // Every pane parser reads it from the next DCS on, so a change
            // applies to panes that already exist.
            vt100::set_allow_passthrough(matches!(value, "on" | "all"));
        }
        "copy-command" => { app.copy_command = value.to_string(); }
        "set-clipboard" => { app.set_clipboard = value.to_string(); }
        // `command-alias[N]` too: it fell to the catch all below and was kept
        // as text, so a tmux config's aliases never existed.
        name if crate::command_alias::is_alias_option(name) => {
            crate::command_alias::write(&app.command_aliases).set(name, value, false)?;
        }
        "warm-pool-size" => {
            set_warm_pool_size(app, value);
        }
        "warm" => {
            app.warm_enabled = matches!(value, "on" | "true" | "1" | "yes");
            // When warm is disabled, kill any existing warm pane AND warm server
            if !app.warm_enabled {
                app.warm_pane.target = 0;
                app.warm_pane.kill_all();
                // Kill the background warm server process
                let warm_base = if let Some(ref sn) = app.socket_name {
                    format!("{}____warm__", sn)
                } else {
                    "__warm__".to_string()
                };
                let warm_port_path = crate::paths::port_file(&warm_base);
                if let Ok(port_str) = std::fs::read_to_string(&warm_port_path) {
                    if let Ok(port) = port_str.trim().parse::<u16>() {
                        let addr = format!("127.0.0.1:{}", port);
                        let key = crate::session::read_session_key(&warm_base)
                            .unwrap_or_default();
                        let _ = crate::session::send_auth_cmd(
                            &addr,
                            &key,
                            b"kill-server\n",
                        );
                    }
                }
                let _ = std::fs::remove_file(&warm_port_path);
                let warm_key_path = crate::paths::key_file(&warm_base);
                let _ = std::fs::remove_file(&warm_key_path);
            } else if app.warm_pane.target == 0 {
                // Turning warm back on restores the configured depth, not the
                // zero that turning it off left behind.
                app.warm_pane.target = crate::types::default_warm_pool_size().max(1);
            }
        }
        "claude-code-fix-tty" => {
            app.claude_code_fix_tty = matches!(value, "on" | "true" | "1" | "yes");
        }
        "claude-code-force-interactive" => {
            app.claude_code_force_interactive = matches!(value, "on" | "true" | "1" | "yes");
        }
        "session-group" => {
            if value.is_empty() || value == "none" {
                app.session_group = None;
            } else {
                app.session_group = Some(value.to_string());
            }
        }
        "extended-keys" => {
            // Kept as text for `show`, and handed to the pane parsers, which
            // consult it when an application asks for a key mode exactly as
            // tmux's input.c reads `global_options` (issue #860).
            app.builtin_text_options.insert(option.to_string(), value.to_string());
            vt100::set_extended_keys_option(extended_keys_option_number(value));
        }
        "input-buffer-size" => {
            // Kept as text for `show`, and handed to the pane parsers, which
            // hold a sixel DCS to it as tmux's input_input holds its strings
            // (input.c); tmux's options.c calls input_set_buffer_size the
            // same way when the option changes.
            if let Ok(bytes) = value.trim().parse::<usize>() {
                app.builtin_text_options.insert(option.to_string(), value.to_string());
                vt100::set_input_buffer_size(bytes);
            }
        }
        _ => {
            // Store @user-options in a dedicated map (NOT environment) to avoid
            // leaking into child shell env vars (#105). This is the `-g`
            // write; the other scopes go through apply_set_user_option.
            if option.starts_with('@') {
                app.global_session_user_options.insert(option.to_string(), value.to_string());
            } else if option == "default-terminal" {
                // tmux sets the TERM env var from this option (#137)
                app.environment.insert("TERM".to_string(), value.to_string());
            } else if crate::server::option_catalog::is_valid_option_name(option) {
                // A name tmux's table knows that psmux has no setter for
                // (visual-silence, lock-command, backspace): kept as text so
                // `show` reads it back as tmux would. Never the environment,
                // whatever the spelling: an option is not a shell variable
                // (#137 for hyphenated names, #846 for plain ones).
                app.builtin_text_options.insert(option.to_string(), value.to_string());
            } else {
                // tmux options_match finds no table entry and refuses the
                // name: cmd-set-option.c:269 "invalid option: %s" (#846).
                // The old fallback stored a plain name in the environment
                // map, where `show -gv NAME` read it back and `set -gu NAME`
                // could not clear it.
                return Err(format!("invalid option: {}", option));
            }
        }
    }
    Ok(())
}

/// Catalog options psmux stores per pane, in the order `show-options -p`
/// prints them.
///
/// `set-option -p` accepts two catalog names ([`apply_set_pane_option`]):
/// `remain-on-exit` and `remain-on-exit-format`, which a pane can inherit
/// from its window and then the global store. Everything else it stores is a USER option (`@mouse-force`,
/// and since #728 any `@name`). tmux prints a user option from the
/// table's own entries (cmd-show-options.c:249-254, the `options_table_entry(o)
/// == NULL` walk) and never invents an inherited one for it, so only the
/// catalog name belongs here.
pub(crate) const PANE_OPTION_NAMES: &[&str] = &[
    "remain-on-exit", "remain-on-exit-format", "scroll-on-clear", "cursor-colour",
    // tmux's window and pane drawing options (#1175, crate::pane_style).
    "window-style", "window-active-style", "pane-border-style",
    "pane-active-border-style", "pane-border-format", "pane-border-lines",
    "pane-border-status",
];

/// Resolve a `set-option -p` / `show-options -p` target to the pane it names.
///
/// `raw` is "" for the active pane, or a `%N` / `N` pane id. The TCP routes
/// resolve and focus a richer spelling before they get here (connection.rs
/// `pane_scope_target`), but the command prompt and config route hand over
/// what was typed, so a `sess:win.pane` spec is resolved like any other pane
/// target rather than silently meaning the active pane.
pub(crate) fn resolve_option_target_pane<'a>(
    app: &'a mut AppState,
    raw: &str,
) -> Option<&'a mut crate::types::Pane> {
    let raw = raw.trim().trim_matches('"');
    if raw.is_empty() {
        let window = app.windows.get_mut(app.active_idx)?;
        return crate::tree::active_pane_mut(&mut window.root, &window.active_path);
    }
    let id = match raw.trim_start_matches('%').parse::<usize>() {
        Ok(id) => id,
        Err(_) => {
            let (window_pos, path) = crate::window_ops::resolve_pane_spec(app, raw).ok()?;
            let window = app.windows.get(window_pos)?;
            crate::tree::get_active_pane_id_at_path(&window.root, &path)?
        }
    };
    crate::tree::find_pane_mut_by_id_global(app, id)
}

/// The whole of `set-option -p [-u|-a|-o] [-q] [-t pane] <name> [value]`,
/// shared by the TCP/CLI routes, the in-TUI command prompt and the config
/// file so every route lands the same write (#728).
///
/// tmux keeps an options table on every pane and puts ANY `@name` user option
/// there (cmd-set-option.c with `-p` picks `wp->options`; a user option has no
/// table entry so it takes the scope of the flags). `#{@name}` for that pane
/// then resolves pane, window, session, global in that order (options.c
/// `options_get` walks `oo->parent`). psmux used to accept only
/// `remain-on-exit` and `@mouse-force` here and refused every other user
/// option, which broke `omx team` and the Claude Code teammate backend.
///
/// Semantics, each verified against tmux 3.4:
/// * `-u` removes the pane's own entry (an absent one is not an error), so the
///   pane inherits again.
/// * `-a` appends to the pane's OWN value only (options_set_string looks the
///   name up with options_get_only), never to an inherited one.
/// * `-o` on a name the pane already owns is `already set: <name>`, silent
///   under `-q`.
/// * A non `@` name other than the per pane catalog options psmux implements
///   stays a loud refusal, never a silently stored no-op (#580).
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_set_pane_option(
    app: &mut AppState,
    target: &str,
    option: &str,
    value: &str,
    unset: bool,
    append: bool,
    only_if_unset: bool,
    quiet: bool,
) -> String {
    // pane-colours keeps its own pane tables (#980).
    if crate::pane_colours::is_name(option) {
        return crate::pane_colours::apply_set(
            app,
            crate::pane_colours::Scope::Pane,
            target,
            option,
            value,
            unset,
            append,
            only_if_unset,
            quiet,
        );
    }
    // The window and pane drawing options (#1175).
    if crate::pane_style::is_name(option) {
        return crate::pane_style::apply_set(
            app, target, option, value, unset, append, only_if_unset, quiet,
        );
    }
    let Some(pane) = resolve_option_target_pane(app, target) else {
        return format!("ERROR: can't find pane: {}", target);
    };
    let store = &mut pane.pane_options;
    match option {
        "remain-on-exit" | "@mouse-force" => {
            // These two predate the general store and keep their validation.
            // An empty value without -u still means "unset", as it always did.
            if unset || value.is_empty() {
                store.remove(option);
                return String::new();
            }
            let valid = if option == "remain-on-exit" {
                crate::types::RemainOnExit::parse(value).is_some()
            } else {
                matches!(value, "on" | "off" | "1" | "0" | "true" | "false" | "yes" | "no")
            };
            if !valid {
                return if option == "remain-on-exit" {
                    format!("ERROR: set-option -p remain-on-exit: bad value '{}' (want on, off, failed, key or failed-key)", value)
                } else {
                    format!("ERROR: set-option -p @mouse-force: bad value '{}' (want on or off)", value)
                };
            }
            if only_if_unset && store.contains_key(option) {
                return if quiet { String::new() } else { format!("ERROR: already set: {}", option) };
            }
            store.insert(option.to_string(), value.to_string());
            String::new()
        }
        // tmux's window and pane flag (options-table.c:1723).
        "scroll-on-clear" => {
            if unset || value.is_empty() {
                store.remove(option);
                app.scroll_on_clear.changed();
                return String::new();
            }
            if let Err(error) = crate::server::option_catalog::validate_option_value(option, value) {
                return format!("ERROR: {}", error);
            }
            if only_if_unset && store.contains_key(option) {
                return if quiet { String::new() } else { format!("ERROR: already set: {}", option) };
            }
            store.insert(option.to_string(), value.to_string());
            app.scroll_on_clear.changed();
            String::new()
        }
        // tmux's window and pane colour (options-table.c:354). Empty is the
        // default, no colour, so only -u removes a pane's own value.
        "cursor-colour" => {
            if unset {
                store.remove(option);
                app.cursor_colour.changed();
                return String::new();
            }
            if let Err(error) = crate::cursor_colour::validate(value) {
                return format!("ERROR: {}", error);
            }
            if only_if_unset && store.contains_key(option) {
                return if quiet { String::new() } else { format!("ERROR: already set: {}", option) };
            }
            store.insert(option.to_string(), value.to_string());
            app.cursor_colour.changed();
            String::new()
        }
        // tmux's window and pane option (options-table.c:1710): a pane's own
        // text wins over its window's. An empty value is a real value here,
        // which writes nothing on the dead pane, so only -u removes it.
        "remain-on-exit-format" => {
            if unset {
                store.remove(option);
                return String::new();
            }
            if only_if_unset && store.contains_key(option) {
                return if quiet { String::new() } else { format!("ERROR: already set: {}", option) };
            }
            let stored = if append {
                format!("{}{}", store.get(option).map(String::as_str).unwrap_or(""), value)
            } else {
                value.to_string()
            };
            store.insert(option.to_string(), stored);
            String::new()
        }
        name if name.starts_with('@') && name.len() > 1 => {
            if unset {
                store.remove(name);
                return String::new();
            }
            if only_if_unset && store.contains_key(name) {
                return if quiet { String::new() } else { format!("ERROR: already set: {}", name) };
            }
            let stored = if append {
                format!("{}{}", store.get(name).map(String::as_str).unwrap_or(""), value)
            } else {
                value.to_string()
            };
            store.insert(name.to_string(), stored);
            String::new()
        }
        // Loud refusal, never a silent stored no-op: the Claude Code teammate
        // backend checked nothing but exit codes and a swallowed pane option
        // looked exactly like success (#580).
        other => format!(
            "ERROR: pane-scoped option '{}' is not supported (supported: remain-on-exit, remain-on-exit-format, scroll-on-clear, cursor-colour, window-style, window-active-style, pane-border-style, pane-active-border-style, pane-border-format, pane-border-lines, pane-border-status, @mouse-force, any @user option)",
            other
        ),
    }
}

/// What `#{@name}` expands to for a pane, or with no pane or window in hand.
///
/// tmux's format_find reads the server table first, then the pane's chain
/// (pane, window, global window), then the session's (session, global
/// session) (format.c:4624-4634 at tag 3.8).
pub(crate) fn pane_user_option(
    app: &AppState,
    window: Option<&crate::types::Window>,
    pane: Option<&crate::types::Pane>,
    name: &str,
) -> Option<String> {
    // `#{@u[0]}` reads @u (option_catalog::read_name).
    let name = crate::server::option_catalog::read_name(name);
    app.server_user_options
        .get(name)
        .or_else(|| pane.and_then(|p| p.pane_options.get(name)))
        .or_else(|| window.and_then(|w| w.window_options.get(name)))
        .or_else(|| app.global_window_user_options.get(name))
        .or_else(|| app.session_user_options.get(name))
        .or_else(|| app.global_session_user_options.get(name))
        .cloned()
}

/// Body of `show-options -p [-A]` for one pane.
///
/// `listing` is the server's `ShowPaneOptions` reply: one `name value` pair per
/// line for every option the pane actually stores. Without `-A` that IS the
/// answer, which is what tmux prints. With `-A` every catalog name the pane
/// does not own is appended with its inherited value and a `*`, the same rule
/// [`render_window_options_for`] applies one scope up (#655); before that `-A`
/// was silently a no-op on a bare pane listing while it already worked for a
/// named `-p` query (#647).
pub(crate) fn render_pane_options<F>(
    listing: &str,
    include_inherited: bool,
    mut inherited: F,
) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    // A refusal from the server (unknown pane target) is not an option
    // listing; hand it straight back so the caller still reports it.
    if listing.starts_with("ERROR:") {
        return format!("{}\n", listing);
    }
    let owns = |name: &str| -> bool {
        listing
            .lines()
            .any(|line| line.split(' ').next() == Some(name))
    };
    let mut output = String::new();
    for line in listing.lines() {
        if !line.trim().is_empty() {
            output.push_str(line);
            output.push('\n');
        }
    }
    if include_inherited {
        for name in PANE_OPTION_NAMES {
            if owns(name) {
                continue;
            }
            if let Some(value) = inherited(name) {
                output.push_str(&format!("{}* {}\n", name, value));
            }
        }
    }
    output
}

/// Pick one entry out of a pane option listing for `show-options -p <name>`.
///
/// `listing` is the server's `ShowPaneOptions` reply: one `name value` pair per
/// line for every option the pane actually stores. tmux answers a named query
/// from the pane's own store and prints nothing at all when the option is not
/// set there, unless `-A` is given, in which case the inherited value is shown
/// with a `*` marker (cmd-show-options.c:192-207). `-v` drops the name and
/// prints the bare value, which is the contract automation compares against
/// `on` / `off` (#647 WIN-02).
///
/// The returned string is ready to write, newline included, or empty when tmux
/// would print nothing.
pub(crate) fn select_pane_option_line<F>(
    listing: &str,
    name: &str,
    values_only: bool,
    include_inherited: bool,
    mut inherited: F,
) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    // A refusal from the server (unknown pane target) is not an option
    // listing; hand it straight back so the caller still reports it.
    if listing.starts_with("ERROR:") {
        return format!("{}\n", listing);
    }
    for line in listing.lines() {
        let (key, value) = match line.split_once(' ') {
            Some((k, v)) => (k, v),
            None => (line, ""),
        };
        if key != name {
            continue;
        }
        return if values_only {
            format!("{}\n", value)
        } else {
            format!("{} {}\n", key, value)
        };
    }
    if include_inherited {
        if let Some(value) = inherited(name) {
            return if values_only {
                format!("{}\n", value)
            } else {
                format!("{}* {}\n", name, value)
            };
        }
    }
    String::new()
}

/// [`select_pane_option_line`] plus tmux's verdict on a user option the pane
/// does not have (#728).
///
/// tmux 3.4 cmd-show-options.c: when the named option is not found and the
/// name starts with `@`, `-q` prints nothing at exit 0 and anything else is
/// `invalid option: @name` at exit 1. A catalog name the pane does not own
/// still prints nothing, which is what the #647 contract already does.
pub(crate) fn pane_option_query_reply<F>(
    listing: &str,
    name: &str,
    values_only: bool,
    include_inherited: bool,
    quiet: bool,
    inherited: F,
) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    let out = select_pane_option_line(listing, name, values_only, include_inherited, inherited);
    if out.is_empty() && name.starts_with('@') && !quiet {
        return format!("ERROR: invalid option: {}\n", name);
    }
    out
}

#[cfg(test)]
#[path = "../../tests-rs/test_issue647_show_options_value.rs"]
mod tests_issue647_show_options_value;

#[cfg(test)]
#[path = "../../tests-rs/test_issue728_pane_user_options.rs"]
mod tests_issue728_pane_user_options;

#[cfg(test)]
#[path = "../../tests-rs/test_issue803_session_options.rs"]
mod tests_issue803_session_options;

#[cfg(test)]
#[path = "../../tests-rs/test_issue648_window_scoped_options.rs"]
mod tests_issue648_window_scoped_options;

#[cfg(test)]
#[path = "../../tests-rs/test_issue1153_user_option_scopes.rs"]
mod tests_issue1153_user_option_scopes;

#[cfg(test)]
#[path = "../../tests-rs/test_issue795_followup_scope.rs"]
mod tests_issue795_followup_scope;

#[cfg(test)]
#[path = "../../tests-rs/test_issue655_show_options_window_listing.rs"]
mod tests_issue655_show_options_window_listing;

#[cfg(test)]
#[path = "../../tests-rs/test_issue266_per_window_autorename.rs"]
mod tests_issue266_per_window_autorename;

#[cfg(test)]
#[path = "../../tests-rs/test_issue278_toggle_bool_option.rs"]
mod tests_issue278_toggle_bool_option;

#[cfg(test)]
#[path = "../../tests-rs/test_issue535_setoption_no_value.rs"]
mod tests_issue535_setoption_no_value;

#[cfg(test)]
#[path = "../../tests-rs/test_issue559_monitor_silence_options.rs"]
mod tests_issue559_monitor_silence_options;

#[cfg(test)]
#[path = "../../tests-rs/test_issue923_remain_on_exit.rs"]
mod tests_issue923_remain_on_exit;

#[cfg(test)]
#[path = "../../tests-rs/test_issue919_input_buffer_size.rs"]
mod tests_issue919_input_buffer_size;

#[cfg(test)]
#[path = "../../tests-rs/test_codepoint_widths_array.rs"]
mod tests_codepoint_widths_array;

#[cfg(test)]
#[path = "../../tests-rs/test_issue947_status_format_array.rs"]
mod tests_issue947_status_format_array;

#[cfg(test)]
#[path = "../../tests-rs/test_issue948_status_line_options.rs"]
mod tests_issue948_status_line_options;

#[cfg(test)]
#[path = "../../tests-rs/test_update_environment_array.rs"]
mod tests_update_environment_array;

#[cfg(test)]
#[path = "../../tests-rs/test_terminal_features_array.rs"]
mod tests_terminal_features_array;

#[cfg(test)]
#[path = "../../tests-rs/test_user_keys_array.rs"]
mod tests_user_keys_array;

#[cfg(test)]
#[path = "../../tests-rs/test_env_shim_option.rs"]
mod tests_env_shim_option;
