//! Moves inside one session of the shared server (#798 round 22).
//!
//! break-pane, join-pane, move-pane, move-window and swap-window run in the
//! shared server with the default mode's arms (copied into `dispatch`), as
//! long as everything they name is in the session they run in. A move whose
//! `-s` or `-t` names ANOTHER session of the server is stage 2 of the plan,
//! served since round 23 by the loop before the request reaches `dispatch`
//! (`server::across`, an in process move between two `AppState`s).
//! `cross_session_name` stays in `dispatch` as a guard: a request that still
//! names another session there (none is expected) is refused on the status
//! line instead of acting on this session's window of the same number.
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
    flag_values(words).into_iter().map(|(_, v)| v).collect()
}

/// `source_and_target` with each value's flag (`s` or `t`).
pub fn flag_values(words: &[String]) -> Vec<(char, String)> {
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
                out.push((flag, v.clone()));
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
        // r27: link-window within one session is served (the copied arm);
        // one window shown by two sessions is stage 3.
        CtrlReq::LinkWindowReq { src, dst, .. } => ("link-window", [src.as_deref(), dst.as_deref()]),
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
