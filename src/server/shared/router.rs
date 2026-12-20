//! Request routing of the shared server (#798 step 2). Pure: no sockets.
//!
//! A shared server gives each of its sessions its own listener, so the
//! listener a connection arrives on already says which session it is for.
//! What is left to decide per connection is whether the shared server serves
//! the request at all: the step 2 server handles a subset of commands (it
//! carries a copy of the per session handlers for those only), and anything
//! else is answered by `reply` in the per session server's unknown command
//! shape, before the connection reaches the shared protocol handler.

/// Commands (and their aliases) a one shot connection may run on a shared
/// server in step 2. The attach protocol lines an attached client sends are
/// listed too, because a client can send them on a one shot connection.
pub const SUPPORTED: &[&str] = &[
    // windows and panes
    "new-window", "neww",
    "split-window", "splitw",
    "kill-pane", "killp",
    "kill-window", "killw",
    "select-window", "selectw",
    "select-pane", "selectp",
    "next-window", "next",
    "previous-window", "prev",
    "last-window", "last",
    "last-pane", "lastp",
    "rename-window", "renamew",
    "set-pane-title",
    "switch-client", "switchc",
    "select-layout", "selectl",
    "next-layout", "nextl",
    "previous-layout", "prevl",
    "rotate-window", "rotatew",
    "swap-pane", "swapp",
    "respawn-pane", "respawnp",
    "clear-history", "clearhist",
    "respawn-window", "respawnw",
    "resize-window", "resizew",
    "find-window", "findw",
    // r27 (#767 in shared mode): floating panes. The dispatch arm is copied
    // from run_server; a refused `new-pane` printed `unknown command`, so a
    // script's `new-pane -P` got that text back as its pane id.
    "new-pane", "newp",
    // round 21: the dispatcher had their arms (copied), but a line on a
    // session's listener (a script, a hook, a sourced file) was refused here
    "resize-pane", "resizep",
    "display-panes", "displayp",
    "clock-mode",
    "send-prefix",
    "command-prompt",
    "choose-tree", "choose-client",
    "list-commands", "lscm",
    // copy mode: the dispatcher had its arms (CopyEnter, CopyModeCmd) from
    // step 2, but a one shot `copy-mode` was refused here, so a script's
    // `copy-mode -t s:` left pane_in_mode at 0 at exit 0
    "copy-mode",
    // round 22: moves within one session, with the default mode's arms
    // (copied); one naming another session stays refused (`moves`)
    "break-pane", "breakp",
    "join-pane", "joinp",
    "move-pane", "movep",
    "move-window", "movew",
    "swap-window", "swapw",
    // r27: link-window and unlink-window within one session, with the
    // default mode's arms (copied); a link naming another session stays
    // refused (`moves::cross_session_name`)
    "link-window", "linkw",
    "unlink-window", "unlinkw",
    // input and output
    "send-keys", "send",
    "send-text", "send-key", "send-paste",
    "capture-pane", "capturep",
    "display-message", "display",
    "show-buffer", "showb",
    "set-buffer", "setb",
    "paste-buffer", "pasteb",
    "list-buffers", "lsb",
    "delete-buffer", "deleteb",
    "save-buffer", "saveb",
    "load-buffer", "loadb",
    // a prompt on the attached client, or one a script answers when nobody
    // is attached (the dispatch arms came in 8bf883ac)
    "confirm-before", "confirm",
    // a sourced file runs in the session it was sent to, and its server wide
    // writes in every session (`shared::source`)
    "source-file", "source",
    // round 22 (#798): served as in the default mode. run-shell's job runs as
    // the session whose listener the line came in on (`serve_session_connection`
    // sets the job identity); wait-for channels are the server's
    // (`shared::wait_for`); if-shell's branches are checked like any line
    // (`first_unsupported_aliased`), because the protocol handler runs the
    // chosen one in place, past this check.
    "run-shell", "run",
    "if-shell", "if",
    "wait-for", "wait",
    "pipe-pane", "pipep",
    "display-menu", "menu",
    "display-popup", "popup",
    "choose-buffer", "chooseb",
    "customize-mode",
    // listings
    "list-windows", "lsw",
    "list-panes", "lsp",
    "list-tree",
    "window-layout",
    "window-dump",
    "dump-layout",
    "dump-state", "dump",
    "show-messages", "showmsgs",
    // sessions and the server
    "session-info",
    "list-sessions", "ls",
    "has-session", "has",
    "kill-session", "kill-ses",
    "kill-server",
    // r27: a `new-session` line on a session's listener (the startup
    // config's job, a sourced file, an if-shell branch, a script's TCP
    // line). The protocol handler's arm runs it as in the default mode: a
    // detached one shot runs the CLI's `new-session` in this namespace,
    // which reaches the control listener of this server; any other start
    // spawns `psmux server -s NAME`, which hands the session to this
    // server (`forward_server_start`). tmux makes the session in both
    // (cmd-new-session.c); refused here, a config's `new-session -d -s x`
    // was `unknown command: new-session` in config-warnings.log.
    "new-session", "new",
    // round 22: the registry rename (files, port, `ls`), as the default mode
    "rename-session", "rename",
    // options, environment, hooks and key bindings (see `is_global_write`)
    "set-option", "set", "set-window-option", "setw",
    "show-options", "show", "show-window-options", "showw",
    "set-environment", "setenv",
    "show-environment", "showenv",
    "set-hook", "show-hooks",
    "bind-key", "bind", "unbind-key", "unbind",
    "list-keys", "lsk",
    // clients: the session's own, as a per session server lists them. A one
    // shot `refresh-client -C/-B/-A/-f` is the handler's own "not a control
    // client" error; `-l` sets a buffer, of which the server keeps one set.
    "list-clients", "lsc",
    "refresh-client", "refresh",
    // round 26: -s detaches the clients of the session it names (the line is
    // routed there, `route`), -t one client of any session and -a every
    // client of the server but one (`server::detach_across`)
    "detach-client", "detach",
    // the attach handshake
    "client-attach", "client-detach", "client-size", "client-flags",
    "client-environ", "client-last-session", "host-colors",
    "prefix-begin", "prefix-end",
    "focus-window", "focus-pane",
    // round 27: the attached client's mouse lines (client.rs), whose dispatch
    // arms were copied in step 2. On the client's PERSISTENT connection they
    // were never gated, but the same line on a one shot connection (a
    // script, a test driving the client's path) answered unknown command, so
    // a wheel notch, a drag or a click did nothing there.
    "mouse-down", "mouse-down-right", "mouse-down-middle",
    "mouse-drag", "mouse-move",
    "mouse-up", "mouse-up-right", "mouse-up-middle",
    "scroll-up", "scroll-down",
    "pane-mouse", "pane-scroll", "pane-hwheel",
    "copy-drag-begin", "mouse-key", "status-mouse", "mouse-forward",
    "split-sizes", "split-resize-done",
    // r27: the overlay lines an attached client sends (the dispatch arms are
    // copied from run_server). A script or a suite drives an open prompt,
    // menu or popup with them on a one shot connection, which was refused
    // here, so `confirm-respond y` or `popup-input` did nothing.
    "confirm-respond", "menu-select", "menu-navigate",
    "popup-input", "popup-input-raw", "overlay-close",
    "display-panes-select", "prompt-done",
    "customize-navigate", "customize-edit", "customize-edit-update",
    "customize-edit-confirm", "customize-edit-cancel",
    "customize-reset-default", "customize-filter",
    // the client that made a session asks it for its config warnings (#370)
    "__config-warnings",
    // r27-shC: psmux's run-command, a line run the way a binding runs it
    // (execute_command_string); the dispatch checks the line it carries.
    "run-command", "runcmd",
    // r28: a CLI `show-prompt-history` / `clear-prompt-history` exits 0 on a
    // per session server (the handler's arms); refused here it was
    // `unknown command` with exit 1. Dispatch arms copied in r28.
    "show-prompt-history", "showphist",
    "clear-prompt-history", "clearphist",
    // r29 (#798 step 2b): an attached client's own protocol commands, whose
    // dispatch arms the shared server already runs for that client. A one
    // shot that waits for OK after AUTH reached the handler unchecked until
    // step 2b and so ran them (test_issue234_choose_buffer's delete-buffer-at
    // and paste-buffer-at); it is checked now, so they are listed.
    "delete-buffer-at", "paste-buffer-at", "paste-buffer-named",
    "zoom-pane", "toggle-sync", "rectangle-toggle", "copy-enter",
    "focus-in", "focus-out", "send-key-raw",
];

/// True when `name` is a command the step 2 shared server runs: listed, or
/// another name of a listed command. The per session CLI and handler take
/// every spelling `cli::full_command_name` resolves (tmux's aliases and the
/// psmux ones, `show-option` for `show-options`, #586), so the shared server
/// takes them too instead of refusing a spelling the list does not repeat.
pub fn is_supported(name: &str) -> bool {
    SUPPORTED.contains(&name)
        || crate::cli::full_command_name(name).is_some_and(|full| SUPPORTED.contains(&full))
}

/// The first command of a command line (or of a `;` list) the shared server
/// does not run, if any. tmux parses the whole list before it runs any of it,
/// so one unsupported command anywhere refuses the whole line.
pub fn first_unsupported(line: &str) -> Option<String> {
    first_unsupported_aliased(line, |_| None)
}

/// `first_unsupported` with the session's command aliases applied first
/// (#897 B), the way the protocol handler applies them (connection.rs: an
/// alias runs every command of its value, which is parsed like any command
/// line and not expanded again, tmux cmd_parse_expand_alias), so
/// `command-alias 'list-tree=resize-pane -Z'` cannot carry a refused command
/// in under a supported name, nor can `'lw=list-windows ; resize-pane -Z'`
/// after a supported one. `alias` maps a command name to its alias value.
pub fn first_unsupported_aliased(line: &str, alias: impl Fn(&str) -> Option<String>) -> Option<String> {
    first_unsupported_in(line, &alias)
}

fn first_unsupported_in(line: &str, alias: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    first_refused_in(line, alias, &|words: &[String]| is_supported(&words[0]))
}

/// Commands the namespace's held EMPTY server answers (#798 step 3, #897 D):
/// the ones tmux runs on a server with no session (measured, tmux 3.4:
/// `start-server \; set -g exit-empty off`, then `display -p '#{pid}'`,
/// `show -g`, `ls`, `list-keys` and `new-session` work there, while
/// `new-window`, `split-window`, `list-windows`, `send-keys`,
/// `kill-session`, `has-session`, `capture-pane` and `list-panes` fail with
/// `no current target`). The held server is an `AppState` with no window, so
/// anything else would act on that hidden state instead of failing.
pub const HELD_SERVES: &[&str] = &[
    "display-message",
    "show-options", "show-window-options",
    "set-option", "set-window-option",
    "set-environment", "show-environment",
    "set-hook", "show-hooks",
    "bind-key", "unbind-key", "list-keys",
    "list-commands",
    "list-sessions", "list-clients",
    "kill-server",
    "new-session",
    "source-file", "if-shell", "run-shell", "wait-for",
    "set-buffer", "show-buffer", "list-buffers", "delete-buffer",
    "save-buffer", "load-buffer",
    "show-messages",
    "__config-warnings",
    // the CLI's barrier after a set-option (main.rs: `set ...\nsession-info`,
    // "its response proves the preceding mutation has been applied")
    "session-info",
];

/// True when the held empty server answers `name` (`HELD_SERVES`), in any
/// spelling the CLI takes.
pub fn held_serves(name: &str) -> bool {
    HELD_SERVES.contains(&name)
        || crate::cli::full_command_name(name).is_some_and(|full| HELD_SERVES.contains(&full))
}

/// `held_serves` for a whole command: `list-windows -a` and `list-panes -a`
/// list the server's windows and panes, which needs no session (tmux prints
/// nothing for them on an empty server, at exit 0); without `-a` they list a
/// session's.
fn held_serves_command(words: &[String]) -> bool {
    let name = words[0].as_str();
    if held_serves(name) {
        return true;
    }
    let full = crate::cli::full_command_name(name).unwrap_or(name);
    if !matches!(full, "list-windows" | "list-panes") {
        return false;
    }
    // getopt: `-F`, `-f` and `-t` take a value (the rest of the word or the
    // next one), so the `-a` in `-F -a` is a format, not the flag.
    let mut i = 1;
    while let Some(w) = words.get(i) {
        if !w.starts_with('-') || w.len() < 2 || w == "--" {
            break;
        }
        for (k, c) in w[1..].char_indices() {
            match c {
                'a' => return true,
                'F' | 'f' | 't' => {
                    if k + 2 == w.len() {
                        i += 1;
                    }
                    break;
                }
                _ => {}
            }
        }
        i += 1;
    }
    false
}

/// The first command of a line (aliases and if-shell branches as
/// `first_unsupported_aliased`) that needs a session, which the held empty
/// server does not have: tmux answers it `no current target`.
pub fn first_needing_session_aliased(line: &str, alias: impl Fn(&str) -> Option<String>) -> Option<String> {
    first_refused_in(line, &alias, &held_serves_command)
}

/// The first command of `line` (aliases expanded, if-shell branches walked)
/// whose words `accept` refuses, by name.
fn first_refused_in(line: &str, alias: &dyn Fn(&str) -> Option<String>, accept: &dyn Fn(&[String]) -> bool) -> Option<String> {
    for part in crate::config::split_chained_commands_pub(line.trim()) {
        let words = crate::commands::parse_command_line(&part);
        let Some(name) = words.first().cloned() else { continue };
        let commands: Vec<Vec<String>> = match alias(&name) {
            Some(value) => crate::config::split_chained_commands_pub(&value)
                .iter()
                .map(|command| crate::commands::parse_command_line(command))
                .filter(|w| !w.is_empty())
                .collect(),
            None => vec![words],
        };
        if let Some(words) = commands.into_iter().find(|w| !accept(w)) {
            return Some(words[0].clone());
        }
        // round 22: an if-shell's branches, aliases applied the same way.
        for branch in if_shell_branches_of(&part, alias) {
            if let Some(name) = first_refused_in(&branch, alias, accept) {
                return Some(name);
            }
        }
    }
    None
}

/// The branch command lines of the if-shell commands in one command (its
/// alias value's commands when it is an alias), the true one and the false
/// one, as the protocol handler reads them (connection.rs `if_shell_parts`:
/// flags before the first operand, `{ ... }` blocks as one operand). The
/// condition is a shell command (or a format with -F), not a command line.
fn if_shell_branches_of(command: &str, alias: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let words = crate::commands::parse_command_line(command);
    let Some(name) = words.first() else { return Vec::new() };
    let commands: Vec<Vec<String>> = match alias(name) {
        Some(value) => crate::config::split_chained_commands_pub(&value)
            .iter()
            .map(|c| crate::commands::parse_command_line(c))
            .collect(),
        None => vec![words],
    };
    let mut out = Vec::new();
    for words in commands {
        if matches!(words.first().map(String::as_str), Some("if-shell" | "if")) {
            out.extend(if_shell_branches(&words[1..]));
        }
    }
    out
}

/// The true and false branches of if-shell's words (after the name).
pub fn if_shell_branches(args: &[String]) -> Vec<String> {
    let mut positional: Vec<String> = Vec::new();
    let mut block: Vec<String> = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        i += 1;
        if depth == 0 {
            if a == "{" {
                depth = 1;
                block.clear();
            } else if positional.is_empty() && a.len() > 1 && a.starts_with('-') && a != "--" {
                // getopt: -t takes a value (the rest of the word or the next one)
                if a.ends_with('t') && !a[1..a.len() - 1].contains('t') {
                    i += 1;
                }
            } else if positional.is_empty() && a == "--" {
                continue;
            } else {
                positional.push(a.to_string());
            }
            continue;
        }
        match a {
            "{" => {
                depth += 1;
                block.push(a.to_string());
            }
            "}" => {
                depth -= 1;
                if depth == 0 {
                    positional.push(block.join(" "));
                } else {
                    block.push(a.to_string());
                }
            }
            _ => block.push(crate::util::quote_arg_if_needed(a)),
        }
    }
    positional.into_iter().skip(1).take(2).collect()
}

/// The flag letters of a command's leading options, values skipped.
fn flag_letters(words: &[String], value_flags: &[char]) -> Vec<char> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = &words[i];
        if w == "--" || !w.starts_with('-') || w.len() < 2 {
            break;
        }
        let chars: Vec<char> = w[1..].chars().collect();
        for (j, c) in chars.iter().enumerate() {
            out.push(*c);
            if value_flags.contains(c) {
                if j + 1 == chars.len() {
                    i += 1; // the value is the next word
                }
                break; // or the rest of this word
            }
        }
        i += 1;
    }
    out
}

/// True when one command (no `;` list) writes tmux's SERVER WIDE state: a
/// global or server option (`set -g`, `set -s`, `setw -g`), a global hook
/// (`set-hook -g`), the global environment (`setenv -g`), or a key binding
/// (key tables are server wide in tmux, key-bindings.c). tmux keeps one copy
/// of each for the whole server; the step 2 shared server keeps one per
/// session (each session is a full per session `AppState`), so it applies such
/// a write to every session it holds and replays it on sessions created later.
pub fn is_global_write(command: &str) -> bool {
    let words = crate::commands::parse_command_line(command);
    let Some((name, rest)) = words.split_first() else { return false };
    match name.as_str() {
        "set-option" | "set" => {
            let f = flag_letters(rest, &['t']);
            f.contains(&'g') || f.contains(&'s')
        }
        "set-window-option" | "setw" => flag_letters(rest, &['t']).contains(&'g'),
        "set-hook" => flag_letters(rest, &['t']).contains(&'g'),
        "set-environment" | "setenv" => flag_letters(rest, &['t']).contains(&'g'),
        "bind-key" | "bind" | "unbind-key" | "unbind" => true,
        _ => false,
    }
}

/// The commands of a line that write server wide state (see
/// `is_global_write`), in order, as they are applied to the OTHER sessions:
/// without a `-t` target (a global write needs none, and a target naming a
/// sibling session would make `execute_command_string` forward the command
/// over TCP to that session's listener, which is served by the very loop
/// thread waiting for the reply).
pub fn global_writes(line: &str) -> Vec<String> {
    crate::config::split_chained_commands_pub(line.trim())
        .into_iter()
        .filter(|p| is_global_write(p))
        .map(|p| without_target(&p))
        .collect()
}

/// A set-option / set-hook / set-environment command with its `-t TARGET`
/// removed from the leading flags. Other commands come back unchanged.
pub fn without_target(command: &str) -> String {
    let words = crate::commands::parse_command_line(command);
    let Some(name) = words.first() else { return command.to_string() };
    if !matches!(
        name.as_str(),
        "set-option" | "set" | "set-window-option" | "setw" | "set-hook" | "set-environment" | "setenv"
    ) {
        return command.to_string();
    }
    let mut out: Vec<String> = vec![name.clone()];
    let mut operands: Vec<String> = Vec::new();
    let mut i = 1;
    while i < words.len() {
        let w = &words[i];
        if w == "--" || !w.starts_with('-') || w.len() < 2 {
            operands.extend(words[i..].iter().cloned());
            break;
        }
        let chars: Vec<char> = w[1..].chars().collect();
        let mut kept = String::from("-");
        let mut skip_next = false;
        for (j, c) in chars.iter().enumerate() {
            if *c == 't' {
                // The value is the rest of this word, or the next word.
                skip_next = j + 1 == chars.len();
                break;
            }
            kept.push(*c);
        }
        if kept.len() > 1 {
            out.push(kept);
        }
        i += if skip_next { 2 } else { 1 };
    }
    // psmux's `set <name> <value> -t <target>` (cli::parse_set_option_args):
    // a target after the operands is a target too. Kept, it reached every
    // other session as part of the write, whose handler forwards a `set`
    // naming another session there (ForwardToOtherSession), so `set -ga
    // @k y -t B:` ran once more in B for every other session.
    if matches!(name.as_str(), "set-option" | "set" | "set-window-option" | "setw") {
        let refs: Vec<&str> = operands.iter().map(String::as_str).collect();
        let parsed = crate::cli::parse_set_option_args(&refs);
        if parsed.target.is_some() {
            operands = parsed.positionals.iter().map(|w| w.to_string()).collect();
        }
    }
    // The command name and its flags as they were; every operand quoted, so
    // spaces and quotes inside a value survive the second parse.
    let mut text = out.join(" ");
    for w in &operands {
        text.push(' ');
        if w == "--" {
            text.push_str(w);
        } else {
            text.push_str(&crate::util::quote_arg(w));
        }
    }
    text
}

/// How a connection opens: the second line after `AUTH`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Opening {
    /// `AUTH <key>` then `PERSISTENT`: an attached client.
    Persistent { key: String },
    /// `AUTH <key>` then `CONTROL`, `CONTROL_QUIET` or `CONTROL_NOECHO`.
    Control { key: String },
    /// `AUTH <key>`, an optional `TARGET <spec>` line, then a command line.
    /// `lines` is how many lines the opening takes, command line included.
    Command { key: String, line: String, lines: usize },
    /// Not enough bytes yet, or no `AUTH` line: leave it to the protocol
    /// handler, which answers exactly as the per session server does.
    Undecided,
}

/// Read the opening of a connection from the bytes peeked off its socket.
pub fn parse_opening(peeked: &[u8]) -> Opening {
    let text = String::from_utf8_lossy(peeked);
    // Only lines whose newline has arrived count.
    let mut lines: Vec<&str> = text.split('\n').collect();
    lines.pop();
    let Some(first) = lines.first() else { return Opening::Undecided };
    let Some(key) = auth_key(first) else {
        return Opening::Undecided;
    };
    let key = key.to_string();
    // A source job's connection (source_job.rs) opens with `SOURCE-JOB` and
    // an optional `CURRENT-FILE <path>` before the usual optional TARGET line,
    // in the order the protocol handler reads them (connection.rs).
    let header = |i: usize| lines.get(i).map(|l| l.trim_end_matches('\r').trim());
    let mut at = 1;
    // A hook's command opens with `NOHOOKS` (commands::NOHOOKS_LINE); the
    // protocol handler reads it first and runs the command with hooks off.
    if header(at) == Some(crate::commands::NOHOOKS_LINE) {
        at += 1;
    }
    if matches!(
        header(at),
        Some(crate::server::source_job::SOURCE_JOB_LINE) | Some(crate::server::source_job::STARTUP_JOB_LINE)
    ) {
        at += 1;
        if header(at).is_some_and(|l| l.starts_with(crate::server::source_job::CURRENT_FILE_PREFIX.trim_end())) {
            at += 1;
        }
    }
    let Some(second) = header(at) else {
        return Opening::Undecided;
    };
    match second {
        "PERSISTENT" if at == 1 => Opening::Persistent { key },
        "CONTROL" | "CONTROL_QUIET" | "CONTROL_NOECHO" if at == 1 => Opening::Control { key },
        s if s.starts_with("TARGET ") => match lines.get(at + 1) {
            Some(l) => Opening::Command { key, line: l.trim_end_matches('\r').trim().to_string(), lines: at + 2 },
            None => Opening::Undecided,
        },
        line => Opening::Command { key, line: line.to_string(), lines: at + 1 },
    }
}

/// True when the peeked bytes start with a whole `AUTH <key>` line naming
/// `key` (an opening that is still `Undecided` after it: no command line yet).
pub fn opening_authenticates(peeked: &[u8], key: &str) -> bool {
    let Some(end) = peeked.iter().position(|b| *b == b'\n') else { return false };
    let first = String::from_utf8_lossy(&peeked[..end]);
    auth_key(&first) == Some(key)
}

/// The key of an `AUTH <key>` line, without the native run-shell capability
/// a CLI run-shell appends (`AUTH <key> PSMUX_RUN_SHELL_NATIVE_V1`), which the
/// protocol handler strips the same way (connection.rs). Unstripped, the
/// key never matched: the peek waited out its whole 2 s deadline for a
/// command line the CLI sends only after the handler's acknowledgement, so
/// every `run-shell` from the CLI took 2 s on a shared server.
fn auth_key(first: &str) -> Option<&str> {
    let key = first.trim_end_matches('\r').strip_prefix("AUTH ")?.trim();
    Some(
        key.strip_suffix(crate::run_shell::AUTH_CAPABILITY)
            .and_then(|k| k.strip_suffix(' '))
            .unwrap_or(key),
    )
}

/// True when the peeked bytes are exactly one whole `AUTH <key> <capability>`
/// line of a CLI run-shell (`run_shell::negotiate`): that client sends nothing
/// more until the handler acknowledges the capability.
pub fn opening_negotiates_run_shell(peeked: &[u8], key: &str) -> bool {
    let Some(end) = peeked.iter().position(|b| *b == b'\n') else { return false };
    if end + 1 != peeked.len() {
        return false;
    }
    let first = String::from_utf8_lossy(&peeked[..end]);
    let first = first.trim_end_matches('\r').trim_end();
    first.ends_with(&format!(" {}", crate::run_shell::AUTH_CAPABILITY)) && auth_key(first) == Some(key)
}

/// True when enough bytes were peeked to decide.
pub fn opening_complete(peeked: &[u8]) -> bool {
    parse_opening(peeked) != Opening::Undecided
}

/// A `new-session` the shared CLI sends to the server's control listener.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewSessionArgs {
    pub name: Option<String>,
    pub window_name: Option<String>,
    pub start_dir: Option<String>,
    /// The directory the CLI ran in: where the session's panes start when no
    /// `-c` is given, as a per session server inherits it.
    pub cwd: Option<String>,
    pub width: Option<u16>,
    pub height: Option<u16>,
    pub command: Option<String>,
    pub raw: Option<Vec<String>>,
    pub env: Vec<(String, String)>,
    pub print: bool,
    pub format: Option<String>,
}

/// Escape a field value for one line of the control protocol.
pub fn encode_field(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for c in v.chars() {
        match c {
            '%' => out.push_str("%25"),
            '\n' => out.push_str("%0A"),
            '\r' => out.push_str("%0D"),
            _ => out.push(c),
        }
    }
    out
}

/// Undo `encode_field`.
pub fn decode_field(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut rest = v;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let code = rest.get(i + 1..i + 3);
        match code {
            Some("25") => out.push('%'),
            Some("0A") => out.push('\n'),
            Some("0D") => out.push('\r'),
            _ => {
                out.push('%');
                rest = &rest[i + 1..];
                continue;
            }
        }
        rest = &rest[i + 3..];
    }
    out.push_str(rest);
    out
}

/// The `field=value` lines (values escaped) for a new-session request.
pub fn new_session_fields(a: &NewSessionArgs) -> Vec<String> {
    let mut out = Vec::new();
    let mut put = |k: &str, v: &str| out.push(format!("{}={}", k, encode_field(v)));
    if let Some(ref v) = a.name { put("name", v); }
    if let Some(ref v) = a.window_name { put("window_name", v); }
    if let Some(ref v) = a.start_dir { put("start_dir", v); }
    if let Some(ref v) = a.cwd { put("cwd", v); }
    if let Some(v) = a.width { put("width", &v.to_string()); }
    if let Some(v) = a.height { put("height", &v.to_string()); }
    if let Some(ref v) = a.command { put("command", v); }
    if let Some(ref raw) = a.raw {
        put("raw", "");
        for r in raw { put("raw_arg", r); }
    }
    for (k, v) in &a.env { put("env", &format!("{}={}", k, v)); }
    if a.print { put("print", "1"); }
    if let Some(ref v) = a.format { put("format", v); }
    out
}

/// Read the decoded `field=value` pairs back into a request.
pub fn new_session_args_from_fields(fields: &[(String, String)]) -> NewSessionArgs {
    let mut a = NewSessionArgs::default();
    for (k, v) in fields {
        match k.as_str() {
            "name" => a.name = Some(v.clone()),
            "window_name" => a.window_name = Some(v.clone()),
            "start_dir" => a.start_dir = Some(v.clone()),
            "cwd" => a.cwd = Some(v.clone()),
            "width" => a.width = v.parse().ok(),
            "height" => a.height = v.parse().ok(),
            "command" => a.command = Some(v.clone()),
            "raw" => a.raw = Some(Vec::new()),
            "raw_arg" => a.raw.get_or_insert_with(Vec::new).push(v.clone()),
            "env" => {
                if let Some((ek, ev)) = v.split_once('=') {
                    a.env.push((ek.to_string(), ev.to_string()));
                }
            }
            "print" => a.print = v == "1",
            "format" => a.format = Some(v.clone()),
            _ => {}
        }
    }
    a
}

#[cfg(test)]
#[path = "../../../tests-rs/test_r27_shared_listener_new_session_link.rs"]
mod tests_r27_shared_listener_new_session_link;

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_shared_held_empty_server.rs"]
mod tests_issue798_shared_held_empty_server;
