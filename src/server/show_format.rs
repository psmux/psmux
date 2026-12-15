//! The `show-options` command line, and the replies that are made from the
//! options read as name, array key and value apart: `-F format`, where one
//! line per option is the format expanded with the `option_*` variables
//! (cmd-show-options.c:185-258 at tag 3.8), the pane scope (`-p`) and hooks
//! (`-H`, or a hook's name).
//!
//! The two connection handlers build the other `name value` lines themselves.

use super::option_catalog::{self, OptionType};
use super::options;
use crate::format::ShownOption;
use crate::option_array::{ArrayKey, OptionArray};
use crate::types::AppState;

/// A parsed `show-options` or `show-window-options` command line.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ShowRequest {
    pub template: Option<String>,
    pub name: Option<String>,
    /// The raw `-t` value.
    pub target: String,
    pub global: bool,
    pub server: bool,
    pub window: bool,
    pub pane: bool,
    pub inherited: bool,
    pub values_only: bool,
    pub quiet: bool,
    pub hooks: bool,
    /// The options a bare `show-options` lists, as the lines it prints for
    /// them without -g or -A. The caller fills them in.
    pub listing: String,
}

impl ShowRequest {
    /// `args` read as tmux's getopt reads them, with its errors. The last `-F`
    /// counts, as args_get takes the last value (arguments.c). Flags after the
    /// option name are read too: tmux refuses them, but
    /// `show-options -v <name> -t <target>` is a common spelling here.
    pub(crate) fn parse(command: &str, args: &[&str]) -> Result<Self, String> {
        let mut request = ShowRequest {
            window: matches!(command, "show-window-options" | "showw" | "show-window-option"),
            name: crate::cli::first_operand(command, args).map(str::to_string),
            ..Default::default()
        };
        let mut operands = 0;
        let mut words = args.iter();
        while let Some(word) = words.next() {
            if *word == "--" {
                operands += words.len();
                break;
            }
            let Some(letters) = word.strip_prefix('-').filter(|rest| !rest.is_empty()) else {
                operands += 1;
                continue;
            };
            for (at, letter) in letters.char_indices() {
                match letter {
                    'F' | 't' => {
                        let rest = &letters[at + 1..];
                        let value = if rest.is_empty() { words.next().copied() } else { Some(rest) };
                        let value = value.ok_or_else(|| format!("-{} expects an argument", letter))?;
                        if letter == 'F' {
                            request.template = Some(value.to_string());
                        } else {
                            request.target = value.trim_matches('"').to_string();
                        }
                        break;
                    }
                    'A' => request.inherited = true,
                    'g' => request.global = true,
                    'H' => request.hooks = true,
                    'p' => request.pane = true,
                    'q' => request.quiet = true,
                    's' => request.server = true,
                    'v' => request.values_only = true,
                    'w' => request.window = true,
                    _ => return Err(format!("unknown flag -{}", letter)),
                }
            }
        }
        if operands > 1 {
            return Err("too many arguments (need at most 1)".to_string());
        }
        Ok(request)
    }

    /// Whether [`render`] makes the reply.
    pub(crate) fn is_rendered(&self) -> bool {
        self.template.is_some()
            || self.pane
            || match &self.name {
                Some(name) => is_hook(name.split('[').next().unwrap_or_default()),
                None => self.hooks,
            }
    }

    /// Whether this asks for the session listing, which the caller has to
    /// supply in `listing`.
    pub(crate) fn lists_session(&self) -> bool {
        self.name.is_none() && !self.pane && !self.window && !self.server
    }
}

/// The options a `show-options` listing names, each once and in its order: an
/// array prints a line per element, and a value with a newline in it leaves
/// lines that name no option.
fn listed_names(listing: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in listing.lines() {
        let word = line.split(' ').next().unwrap_or_default();
        let name = word.split('[').next().unwrap_or_default();
        if !name.starts_with('@')
            && option_catalog::is_valid_option_name(name)
            && !names.iter().any(|seen| seen == name)
        {
            names.push(name.to_string());
        }
    }
    names
}

/// Whether a command line is `show-options -q`, which hides a target that
/// names nothing (cmd-show-options.c:106 and :138) and an option that is
/// not there, but not a wrong flag.
pub(crate) fn is_quiet(command: &str, args: &[&str]) -> bool {
    matches!(
        command,
        "show-options" | "show" | "show-option" | "show-window-options" | "showw" | "show-window-option"
    ) && ShowRequest::parse(command, args).is_ok_and(|request| request.quiet)
}

/// The reply: a line per option, nothing when none matches, or `ERROR: ...`.
pub(crate) fn render(app: &AppState, request: &ShowRequest) -> String {
    if request.template.is_none() && request.lists_session() {
        return session_listing_with_hooks(app, request);
    }
    let shown = match &request.name {
        Some(name) => named(app, request, name),
        None => listing(app, request),
    };
    match shown {
        Ok(entries) => entries
            .into_iter()
            .map(|entry| match &request.template {
                Some(template) => {
                    let line = crate::format::with_shown_option(entry, || {
                        crate::format::expand_format_untimed(template, app)
                    });
                    line + "\n"
                }
                None => plain_line(&entry),
            })
            .collect(),
        Err(_) if request.quiet => String::new(),
        Err(error) => format!("ERROR: {}\n", error),
    }
}

/// `show-options -H` of the session: the lines the connection handlers print
/// without -H, then the hooks.
fn session_listing_with_hooks(app: &AppState, request: &ShowRequest) -> String {
    let mut text = if request.global || request.inherited {
        options::scope_session_listing(app, &request.listing, request.global, request.inherited)
    } else {
        request.listing.clone()
    };
    let table = if request.global {
        options::UserOptionTable::GlobalSession
    } else {
        options::UserOptionTable::Session { inherited: false }
    };
    text += &options::render_user_option_listing(app, table, false);
    if request.values_only {
        text = options::values_of_listing(&text);
    }
    for hook in hook_entries(app, request) {
        text += &plain_line(&hook);
    }
    text
}

/// The line without `-F`, `name[key]* value` or the value alone with `-v`, as
/// the rest of `show-options` writes it.
fn plain_line(option: &ShownOption) -> String {
    if option.values_only {
        return if option.has_value { format!("{}\n", option.value) } else { String::new() };
    }
    let key = option.key.as_ref().map(|key| format!("[{}]", key)).unwrap_or_default();
    let mark = if option.inherited { "*" } else { "" };
    if !option.has_value {
        return format!("{}{}\n", option.name, mark);
    }
    let value = if option.is_hook || option.name == crate::pane_colours::OPTION || !(option.is_user || option.is_array) {
        option.value.clone()
    } else if option.value.is_empty() {
        "''".to_string()
    } else if option.is_user {
        crate::util::quote_arg_if_needed(&option.value)
    } else {
        crate::option_array::show_value(&option.value)
    };
    format!("{}{}{} {}\n", option.name, key, mark, value)
}

/// One option by name (cmd-show-options.c:118-177).
fn named(app: &AppState, request: &ShowRequest, argument: &str) -> Result<Vec<ShownOption>, String> {
    let invalid = || {
        if request.quiet {
            Ok(Vec::new())
        } else {
            Err(format!("invalid option: {}", argument))
        }
    };
    if !option_catalog::is_valid_option_name(argument) {
        return invalid();
    }
    let Ok((base, key)) = crate::option_array::parse_name(argument) else {
        return invalid();
    };
    if base.starts_with('@') {
        return match user_option(app, request, base)? {
            Some((value, parent)) => Ok(vec![user_entry(request, base, key, value, parent)]),
            None => invalid(),
        };
    }
    table_option(app, request, base, key)
}

/// A bare listing: the table options, the `@name` ones of the one table the
/// flags pick, and the hooks with `-H` (cmd_show_options_all).
fn listing(app: &AppState, request: &ShowRequest) -> Result<Vec<ShownOption>, String> {
    let mut entries = options_listing(app, request)?;
    if request.hooks && !request.server {
        entries.extend(hook_entries(app, request));
    }
    Ok(entries)
}

fn hook_entries(app: &AppState, request: &ShowRequest) -> Vec<ShownOption> {
    let scope = crate::show_hooks::ShowHooksArgs {
        global: request.global,
        window: request.window,
        pane: request.pane,
        name: None,
    };
    let mut entries = Vec::new();
    for name in scope.listed(&app.hooks, request.inherited) {
        let commands = hook_items(app, name);
        let parent = commands.is_empty() && !request.global;
        entries.extend(array_entries(request, name, None, commands, parent));
    }
    for entry in &mut entries {
        entry.is_hook = true;
    }
    entries
}

fn options_listing(app: &AppState, request: &ShowRequest) -> Result<Vec<ShownOption>, String> {
    let mut entries = Vec::new();
    if request.server {
        for name in option_catalog::server_option_names() {
            entries.extend(table_option(app, request, name, None)?);
        }
        entries.extend(user_entries(request, &app.server_user_options));
        return Ok(entries);
    }
    if request.pane {
        let pane = target_pane(app, request)?;
        let mut own: Vec<&String> = pane.pane_options.keys().collect();
        own.sort();
        for name in own {
            if name.starts_with('@') {
                entries.push(user_entry(request, name, None, pane.pane_options[name].clone(), false));
            } else {
                entries.extend(table_option(app, request, name, None)?);
            }
        }
        if request.inherited {
            for name in options::PANE_OPTION_NAMES {
                if !pane.pane_options.contains_key(*name) {
                    entries.extend(table_option(app, request, name, None)?);
                }
            }
        }
        return Ok(entries);
    }
    if request.window {
        let window = target_window(app, request)?;
        for name in options::listed_window_options(app, window, request.global) {
            if request.global || request.inherited || !options::window_option_is_inherited(app, window, name) {
                entries.extend(table_option(app, request, name, None)?);
            }
        }
        let own = app.windows.get(window).map(|w| &w.window_options);
        let table = if request.global { Some(&app.global_window_user_options) } else { own };
        entries.extend(table.into_iter().flat_map(|table| user_entries(request, table)));
        return Ok(entries);
    }
    for name in listed_names(&request.listing) {
        entries.extend(table_option(app, request, &name, None)?);
    }
    let table = if request.global { &app.global_session_user_options } else { &app.session_user_options };
    entries.extend(user_entries(request, table));
    Ok(entries)
}

/// The `@name` option in the table the flags pick, and whether it comes from
/// that table's parent (`-A`).
fn user_option(app: &AppState, request: &ShowRequest, name: &str) -> Result<Option<(String, bool)>, String> {
    use options::UserOptionTable as Table;
    let inherited = request.inherited;
    let table = if request.server {
        Table::Server
    } else if request.pane {
        // A pane's parents are its window and the global window table
        // (options_create in window.c).
        let pane = target_pane(app, request)?;
        if let Some(value) = pane.pane_options.get(name) {
            return Ok(Some((value.clone(), false)));
        }
        if !inherited {
            return Ok(None);
        }
        let window = target_window(app, request)?;
        return Ok(options::window_local_option(app, window, name)
            .map(str::to_string)
            .or_else(|| app.global_window_user_options.get(name).cloned())
            .map(|value| (value, true)));
    } else if request.window {
        if request.global {
            Table::GlobalWindow
        } else {
            target_window(app, request)?;
            Table::Window { inherited }
        }
    } else if request.global {
        Table::GlobalSession
    } else {
        Table::Session { inherited }
    };
    Ok(options::lookup_user_option(app, name, &request.target, table))
}

/// An option of the options table: one entry, or one per element of an array.
fn table_option(
    app: &AppState,
    request: &ShowRequest,
    name: &str,
    key: Option<ArrayKey>,
) -> Result<Vec<ShownOption>, String> {
    if crate::pane_colours::is_name(name) {
        use crate::pane_colours::Scope;
        let scope = if request.pane {
            Scope::Pane
        } else if request.global {
            Scope::Global
        } else {
            Scope::Window
        };
        let name = crate::pane_colours::OPTION;
        return Ok(match crate::pane_colours::table(app, scope, pane_target(request), request.inherited)? {
            Some((array, parent)) => array_entries(request, name, key, array_items(array), parent),
            None => Vec::new(),
        });
    }
    if name == crate::command_alias::OPTION {
        let aliases = crate::command_alias::read(&app.command_aliases);
        let items = aliases.items().map(|(key, value)| (key.clone(), value.to_string())).collect();
        return Ok(array_entries(request, name, key, items, false));
    }
    if options::is_stored_array_option(name) {
        let name = crate::option_array::canonical_base(name);
        let parent = request.inherited
            && !request.global
            && options::is_session_option(name)
            && !options::session_overrides(app, name);
        let items = options::array_option_scoped(app, name, request.global).map(array_items).unwrap_or_default();
        return Ok(array_entries(request, name, key, items, parent));
    }
    if is_hook(name) {
        let items = hook_items(app, name);
        // An empty hook is in the global options only.
        if items.is_empty() && !request.global && !request.inherited {
            return Ok(Vec::new());
        }
        return Ok(array_entries(request, name, key, items, false));
    }
    let Some((value, parent)) = scalar(app, request, name)? else {
        return Ok(Vec::new());
    };
    Ok(vec![ShownOption {
        name: name.to_string(),
        key: key.map(|key| key.to_string()),
        value,
        values_only: request.values_only,
        inherited: parent,
        is_string: is_string_option(name),
        has_value: true,
        ..Default::default()
    }])
}

/// The value of an option that is no array, and whether the table asked for
/// inherits it (marked with `-A` only, as tmux looks at the parent only then).
fn scalar(app: &AppState, request: &ShowRequest, name: &str) -> Result<Option<(String, bool)>, String> {
    if request.pane && options::PANE_OPTION_NAMES.contains(&name) {
        let pane = target_pane(app, request)?;
        if let Some(value) = pane.pane_options.get(name) {
            return Ok(Some((value.clone(), false)));
        }
        if !request.inherited {
            return Ok(None);
        }
        let window = target_window(app, request)?;
        return Ok(Some((options::get_window_option_value_for(app, name, Some(window)), true)));
    }
    // `-w` without `-g` answers from the window's own table, as the query
    // without `-F` does (connection.rs window_named_option): an option the
    // window does not hold prints nothing unless `-A` asks for the parent
    // (cmd-show-options.c:144-149 in tmux 3.8), apart from the few libtmux
    // reads (#321). pane-base-index, which only a window holds, is its own.
    if request.window && !request.global && !request.pane {
        let window = target_window(app, request)?;
        let of_window = option_catalog::WINDOW_OPTION_NAMES.contains(&name) || options::is_window_local_only(name);
        if of_window && !options::window_option_is_inherited(app, window, name) {
            return Ok(Some((options::get_window_option_value_for(app, name, Some(window)), false)));
        }
        if !request.inherited && !crate::server::connection::WINDOW_QUERY_GLOBAL_FALLBACK.contains(&name) {
            return Ok(None);
        }
        let value = if options::is_window_option(name) {
            options::get_window_option_value_for(app, name, Some(window))
        } else {
            options::get_option_value(app, name)
        };
        return Ok(Some((value, request.inherited)));
    }
    if options::is_session_option(name) {
        let (value, inherited) = options::session_option_query(app, name, request.global);
        // With `-p` an option the session only inherits prints nothing.
        if request.pane && inherited && !request.inherited {
            return Ok(None);
        }
        return Ok(Some((value, request.inherited && inherited)));
    }
    let of_window = options::is_window_option(name) || options::is_window_local_only(name);
    if of_window && (request.window || request.pane) && !request.global {
        let window = target_window(app, request)?;
        let inherited = options::window_option_is_inherited(app, window, name);
        if request.pane && inherited && !request.inherited {
            return Ok(None);
        }
        let value = options::get_window_option_value_for(app, name, Some(window));
        return Ok(Some((value, request.inherited && inherited)));
    }
    Ok(Some((options::get_option_value(app, name), false)))
}

/// A hook's commands. psmux keeps them in one table, whatever scope set-hook
/// was given, so none is marked as inherited.
fn hook_items(app: &AppState, name: &str) -> Vec<(ArrayKey, String)> {
    let commands = app.hooks.get(name).map(Vec::as_slice).unwrap_or_default();
    commands
        .iter()
        .enumerate()
        .map(|(index, command)| (ArrayKey::Index(index as u32), command.clone()))
        .collect()
}

fn array_items(array: &OptionArray) -> Vec<(ArrayKey, String)> {
    array.iter().map(|(key, value)| (key.clone(), value.to_string())).collect()
}

/// An array's entries (cmd-show-options.c:200-217): the one element asked
/// for, set or not, else each element, else one entry with no value.
fn array_entries(
    request: &ShowRequest,
    name: &str,
    key: Option<ArrayKey>,
    items: Vec<(ArrayKey, String)>,
    parent: bool,
) -> Vec<ShownOption> {
    let hook = is_hook(name);
    let entry = |key: Option<ArrayKey>, value: String, has_value: bool, inherited: bool| ShownOption {
        name: name.to_string(),
        key: key.map(|key| key.to_string()),
        value,
        values_only: request.values_only,
        inherited,
        is_array: true,
        is_hook: hook,
        is_string: is_string_option(name),
        is_user: false,
        has_value,
    };
    if let Some(key) = key {
        let value = items.into_iter().find(|(k, _)| *k == key).map(|(_, value)| value).unwrap_or_default();
        return vec![entry(Some(key), value, true, parent)];
    }
    if items.is_empty() {
        // An empty array asked for by name is never marked inherited
        // (cmd-show-options.c:155-159); a listing marks it.
        return vec![entry(None, String::new(), false, parent && request.name.is_none())];
    }
    items.into_iter().map(|(key, value)| entry(Some(key), value, true, parent)).collect()
}

fn user_entry(
    request: &ShowRequest,
    name: &str,
    key: Option<ArrayKey>,
    value: String,
    inherited: bool,
) -> ShownOption {
    ShownOption {
        name: name.to_string(),
        key: key.map(|key| key.to_string()),
        value,
        values_only: request.values_only,
        inherited,
        is_string: true,
        is_user: true,
        has_value: true,
        ..Default::default()
    }
}

/// The `@name` options of one table, sorted by name as tmux's option tree is.
fn user_entries(
    request: &ShowRequest,
    table: &std::collections::HashMap<String, String>,
) -> Vec<ShownOption> {
    let mut entries: Vec<_> = table.iter().filter(|(name, _)| name.starts_with('@')).collect();
    entries.sort();
    entries
        .into_iter()
        .map(|(name, value)| user_entry(request, name, None, value.clone(), false))
        .collect()
}

fn is_hook(name: &str) -> bool {
    crate::show_hooks::HOOK_TABLE.iter().any(|(hook, _)| *hook == name)
}

/// tmux options that are neither strings nor in psmux's catalog, which keeps
/// them as text (options-table.c at tag 3.8, every entry whose type is not
/// OPTIONS_TABLE_STRING).
const TEXT_KEPT_NON_STRINGS: &[&str] = &[
    "assume-paste-time", "backspace", "buffer-limit", "clear-on-attach",
    "default-client-command", "detach-on-destroy", "exit-unattached",
    "focus-follows-mouse", "initial-repeat-time", "lock-after-time",
    "menu-border-lines", "message-limit", "message-line", "monitor-bell",
    "pane-border-status", "pane-colours", "pane-scrollbars",
    "pane-scrollbars-position", "pane-scrollbars-timeout",
    "popup-border-lines", "prefix-timeout", "prompt-command-cursor-style",
    "prompt-cursor-style", "prompt-history-limit", "status-keys", "theme",
    "tiled-layout-max-columns", "variation-selector-always-wide",
    "visual-activity", "visual-silence", "wrap-search", "xterm-keys",
];

/// Whether tmux keeps the option as a string (OPTIONS_IS_STRING, options.c:126):
/// a flag, a number, a choice, a key, a colour and a command are not.
pub(crate) fn is_string_option(name: &str) -> bool {
    if let Some(definition) = option_catalog::option_definition(name) {
        return matches!(
            definition.option_type,
            OptionType::String | OptionType::ColourString | OptionType::Size
        );
    }
    !is_hook(name)
        && !TEXT_KEPT_NON_STRINGS.contains(&name)
        && !matches!(name, "dim-predictions" | "env-shim" | "history-file-limit")
}

/// The pane part of the target: the connection has already focused the pane a
/// `session:window.pane` names, so only a bare id is left to look up.
fn pane_target(request: &ShowRequest) -> &str {
    let target = request.target.trim();
    let is_id = target.trim_start_matches('%').parse::<usize>().is_ok();
    if request.pane && !is_id { "" } else { target }
}

fn target_window(app: &AppState, request: &ShowRequest) -> Result<usize, String> {
    options::resolve_option_target_window(app, &request.target)
}

fn target_pane<'a>(app: &'a AppState, request: &ShowRequest) -> Result<&'a crate::types::Pane, String> {
    let (window_id, pane_id) = crate::pane_colours::find_pane(app, pane_target(request))?;
    let mut found = None;
    if let Some(window) = app.windows.iter().find(|window| window.id == window_id) {
        crate::pane_colours::window_panes(window, |pane| {
            if pane.id == pane_id {
                found = Some(pane);
            }
        });
    }
    found.ok_or_else(|| format!("can't find pane: %{}", pane_id))
}

#[cfg(test)]
#[path = "../../tests-rs/test_show_options_format.rs"]
mod tests_show_options_format;
