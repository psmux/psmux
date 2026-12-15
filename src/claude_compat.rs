//! Claude Code agent teams: the default-shell answer Claude Code's own
//! pre flight check reads.
//!
//! From 2.1.346 Claude Code runs `tmux show-options -gv default-shell` before
//! it splits a teammate pane, and when the answer does not look like a POSIX
//! shell (`/bin/sh`, `/usr/bin/bash`, ...) it runs every teammate in process
//! instead and shows "Teammates are running in this session, not in panes.
//! Panes need a tmux that reports a POSIX shell, so they aren't supported
//! here, as under psmux." for a few seconds. The pane launch line it would
//! send next is `respawn-pane -k -t %N -- /bin/sh -c "cd ... && exec env ...
//! claude.exe ..."` whatever default-shell says, and psmux runs that line
//! (#1077), so the only thing in the way is the answer to that one query.
//!
//! So that one query, asked by Claude Code itself, answers `/bin/sh`. Nothing
//! else changes:
//!
//! * only `show-options` with `-v` naming `default-shell` alone, the shape
//!   Claude Code sends; a listing, `display-message #{default-shell}` or any
//!   other option answer exactly as before;
//! * only when the process that ran this client is Claude Code: its parent
//!   image is `claude` AND the environment carries a marker Claude Code puts
//!   in its children (`AI_AGENT=claude-code...`, `CLAUDECODE=1` or
//!   `CLAUDE_CODE_ENTRYPOINT`). A script or plugin that Claude Code's shell
//!   tool runs has a shell as its parent, so `$(tmux show -gv default-shell)`
//!   in it still gets the real shell to spawn;
//! * only when the real value is not POSIX looking already;
//! * `PSMUX_CLAUDE_COMPAT=0` (or off, false, no) in the environment turns it
//!   off; `set-environment -g PSMUX_CLAUDE_COMPAT 0` in the config reaches
//!   every pane and so every Claude Code started in one.
//!
//! The server's default-shell is untouched: new windows and panes still
//! spawn the real shell.

/// Environment variable that turns the Claude Code answer off.
pub const OPT_OUT_ENV: &str = "PSMUX_CLAUDE_COMPAT";

/// What Claude Code is told default-shell is.
pub const POSIX_ANSWER: &str = "/bin/sh";

/// True for a value Claude Code's check accepts as a POSIX shell: an absolute
/// forward slash path with no Windows executable suffix.
pub fn looks_posix(value: &str) -> bool {
    let v = value.trim();
    v.starts_with('/') && !v.to_ascii_lowercase().ends_with(".exe")
}

/// True when `args` (the command and its arguments, command first) is a
/// `show-options` asking for the bare value of `default-shell` alone.
pub fn asks_default_shell_value<S: AsRef<str>>(args: &[S]) -> bool {
    let Some(cmd) = args.first() else { return false };
    if !matches!(cmd.as_ref(), "show-options" | "show" | "show-option") {
        return false;
    }
    let mut value_only = false;
    let mut names: Vec<&str> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_ref();
        if a == "--" {
            names.extend(args[i + 1..].iter().map(|s| s.as_ref()));
            break;
        }
        if a == "-t" {
            i += 2;
            continue;
        }
        if a.starts_with('-') && a.len() > 1 {
            let flags = &a[1..];
            // Window or pane scope is not where default-shell lives.
            if flags.contains('w') || flags.contains('p') {
                return false;
            }
            if flags.contains('v') {
                value_only = true;
            }
        } else {
            names.push(a);
        }
        i += 1;
    }
    value_only && names == ["default-shell"]
}

/// True when the client was started by Claude Code itself.
///
/// `parent_image` is the parent process's image name without directory or
/// extension (`claude` for `C:\...\claude.exe`); `env` looks a variable up.
pub fn started_by_claude_code(parent_image: Option<&str>, env: &dyn Fn(&str) -> Option<String>) -> bool {
    let parent_is_claude = parent_image
        .map(|p| p.eq_ignore_ascii_case("claude"))
        .unwrap_or(false);
    if !parent_is_claude {
        return false;
    }
    let ai_agent = env("AI_AGENT")
        .map(|v| v.to_ascii_lowercase().starts_with("claude-code"))
        .unwrap_or(false);
    let claudecode = env("CLAUDECODE").map(|v| v.trim() == "1").unwrap_or(false);
    let entrypoint = env("CLAUDE_CODE_ENTRYPOINT").map(|v| !v.is_empty()).unwrap_or(false);
    ai_agent || claudecode || entrypoint
}

/// True when `PSMUX_CLAUDE_COMPAT` turns the answer off.
pub fn opted_out(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

/// The answer to print instead of `real`, or None to print `real` as is.
///
/// Pure: every input is passed in, so the unit tests drive it directly.
pub fn answer<S: AsRef<str>>(
    args: &[S],
    real: &str,
    parent_image: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<&'static str> {
    if !asks_default_shell_value(args) {
        return None;
    }
    if opted_out(env(OPT_OUT_ENV).as_deref()) {
        return None;
    }
    if looks_posix(real) {
        return None;
    }
    if !started_by_claude_code(parent_image, env) {
        return None;
    }
    Some(POSIX_ANSWER)
}

/// The parent process's image name without directory or extension.
#[cfg(windows)]
fn parent_image() -> Option<String> {
    let ppid = crate::platform::process_kill::current_parent_pid()?;
    crate::platform::process_info::get_process_name(ppid)
}

#[cfg(not(windows))]
fn parent_image() -> Option<String> {
    None
}

/// [`answer`] for this process: its parent and its environment. The parent
/// is only looked up for the one query shape that can be rewritten.
pub fn answer_for_this_client<S: AsRef<str>>(args: &[S], real: &str) -> Option<&'static str> {
    if !asks_default_shell_value(args) {
        return None;
    }
    let env = |k: &str| std::env::var(k).ok();
    let parent = parent_image();
    let a = answer(args, real, parent.as_deref(), &env);
    if a.is_some() {
        crate::debug_log::client_log(
            "claude-compat",
            &format!("default-shell answered {} for Claude Code (real: {})", POSIX_ANSWER, real.trim()),
        );
    }
    a
}

#[cfg(test)]
#[path = "../tests-rs/test_issue1175_claude_compat.rs"]
mod test_issue1175_claude_compat;
