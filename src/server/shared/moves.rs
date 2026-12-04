//! Moves inside one session of the shared server (#798 round 22).
//!
//! break-pane, join-pane, move-pane, move-window and swap-window run in the
//! shared server with the default mode's arms (copied into `dispatch`), as
//! long as everything they name is in the session they run in. A move whose
//! `-s` or `-t` names ANOTHER session of the server is stage 2 of the plan
//! (an in process move between two `AppState`s) and stays refused exactly as
//! before this round: a line on a listener gets the `unknown command` reply
//! (`cross_session_in_line`, checked where the router checks a line), and an
//! attached client's request puts `not supported in shared server mode yet:
//! NAME` on its status line (`cross_session_name`, checked in `dispatch`).
//!
//! A session is named by an explicit session part (`B:1`, `=B:`, `$2:0`), as
//! `commands::foreign_session_in_spec` reads it for the default mode; a bare
//! word or a `%N` / `@N` id stays the session's own business, and the
//! handler answers it as the default mode does.

use crate::types::{AppState, CtrlReq};

/// The commands this module covers, by every name tmux accepts, with the
/// name their refusal shows.
const MOVES: &[(&str, &str)] = &[
    ("break-pane", "break-pane"),
    ("breakp", "break-pane"),
    ("join-pane", "join-pane"),
    ("joinp", "join-pane"),
    ("move-pane", "move-pane"),
    ("movep", "move-pane"),
    ("move-window", "move-window"),
    ("movew", "move-window"),
    ("swap-window", "swap-window"),
    ("swapw", "swap-window"),
];

/// The canonical name of an in session move command, if `name` is one.
pub fn move_command(name: &str) -> Option<&'static str> {
    MOVES.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}

/// The `-s` and `-t` values of one command's words (the command name first),
/// read over its flags the way tmux's getopt reads them: clusters split
/// (`-ds B:1`), `-sVALUE` and `-s=VALUE` spellings, the flags ending at `--`
/// or the first operand.
pub fn source_and_target(words: &[String]) -> Vec<String> {
    let words = crate::cli::normalize_flag_equals(words.to_vec());
    let Some((name, rest)) = words.split_first() else { return Vec::new() };
    let args = crate::cli::expand_flag_clusters(name, rest);
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let w = args[i].as_str();
        if w == "--" || !w.starts_with('-') || w.len() < 2 {
            break;
        }
        // `expand_flag_clusters` left one flag per word, its value (if it
        // takes one) the next word.
        let flag = w[1..].chars().next().unwrap_or('-');
        if w.len() == 2 && crate::cli::flag_takes_value(name, flag) {
            if let (true, Some(v)) = (flag == 's' || flag == 't', args.get(i + 1)) {
                out.push(v.clone());
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    out
}

/// The session part a spec names explicitly: the text before its `:` (an
/// `=` exact match marker kept), or a whole `$N`. None for a spec without one.
pub fn session_part(spec: &str) -> Option<String> {
    let t = spec.trim();
    if let Some((s, _)) = t.split_once(':') {
        let bare = crate::cli::strip_exact_match_prefix(s);
        return (!bare.is_empty()).then(|| s.to_string());
    }
    crate::cli::strip_exact_match_prefix(t).starts_with('$').then(|| t.to_string())
}

/// The first command of a line (aliases applied, as the router applies them)
/// that is an in session move naming another session: `names_other(spec)`
/// says whether a session part names a session of this server other than the
/// one the line runs in. Its canonical name, for the refusal.
pub fn cross_session_in_line(
    line: &str,
    alias: impl Fn(&str) -> Option<String>,
    names_other: impl Fn(&str) -> bool,
) -> Option<String> {
    let mut commands: Vec<String> = Vec::new();
    for part in crate::config::split_chained_commands_pub(line.trim()) {
        let words = crate::commands::parse_command_line(&part);
        let Some(name) = words.first() else { continue };
        match alias(name) {
            Some(value) => commands.extend(crate::config::split_chained_commands_pub(&value)),
            None => commands.push(part),
        }
    }
    for command in commands {
        let words = crate::commands::parse_command_line(&command);
        let Some(canonical) = words.first().and_then(|n| move_command(n)) else { continue };
        let crosses = source_and_target(&words)
            .iter()
            .filter_map(|spec| session_part(spec))
            .any(|s| names_other(&s));
        if crosses {
            return Some(canonical.to_string());
        }
    }
    None
}

/// The name of an attached client's move request whose `-s` or `-t` names
/// another live session (`commands::foreign_session_in_spec`), if it is one.
/// join-pane's `-t` reaches the handler as a resolved target without its
/// session part; a session part there is checked when the request is
/// targeted (`temp_target`), as for any other command.
pub(crate) fn cross_session_name(app: &AppState, req: &CtrlReq) -> Option<&'static str> {
    let (name, specs): (&'static str, [Option<&str>; 2]) = match req {
        CtrlReq::BreakPaneReq { req, .. } => ("break-pane", [req.src.as_deref(), req.dst.as_deref()]),
        CtrlReq::JoinPane { src_raw, same_window, .. } => {
            (if *same_window { "move-pane" } else { "join-pane" }, [src_raw.as_deref(), None])
        }
        CtrlReq::MoveWindow { src, dst, .. } => ("move-window", [src.as_deref(), dst.as_deref()]),
        CtrlReq::SwapWindow { src, dst, .. } => ("swap-window", [src.as_deref(), Some(dst.as_str())]),
        _ => return None,
    };
    specs
        .into_iter()
        .flatten()
        .any(|spec| crate::commands::foreign_session_in_spec(app, spec).is_some())
        .then_some(name)
}

#[cfg(test)]
#[path = "../../../tests-rs/test_issue798_shared_inside_moves.rs"]
mod tests_issue798_shared_inside_moves;
