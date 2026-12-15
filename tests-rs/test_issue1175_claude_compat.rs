// #1175: Claude Code 2.1.346+ reads `show-options -gv default-shell` and runs
// teammates in process unless the answer looks POSIX. Only that query, from
// Claude Code itself, hears /bin/sh.
use super::*;
use std::collections::HashMap;

fn args(s: &str) -> Vec<String> {
    s.split_whitespace().map(|a| a.to_string()).collect()
}

fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let m: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    move |k: &str| m.get(k).cloned()
}

const PWSH: &str = "C:\\Users\\u\\AppData\\Local\\Microsoft\\WindowsApps\\Microsoft.PowerShell_8wekyb3d8bbwe\\pwsh.exe\n";

// What Claude Code 2.1.346 puts in the environment of the tmux.exe it runs
// (measured with a clean parent environment).
fn claude_env() -> impl Fn(&str) -> Option<String> {
    env_of(&[
        ("AI_AGENT", "claude-code_2-1-346_harness"),
        ("CLAUDE_CODE_ENTRYPOINT", "cli"),
        ("TMUX", "/tmp/psmux-1/ns,5000,0"),
    ])
}

#[test]
fn claude_query_from_claude_hears_bin_sh() {
    let a = args("show-options -gv default-shell");
    assert_eq!(answer(&a, PWSH, Some("claude"), &claude_env()), Some("/bin/sh"));
    // The other spellings and flag orders tmux accepts.
    for q in ["show -gv default-shell", "show-option -g -v default-shell", "show -vg default-shell",
              "show -gqv default-shell", "show -v default-shell", "show -gv -- default-shell",
              "show -t work -gv default-shell"] {
        assert_eq!(answer(&args(q), PWSH, Some("Claude"), &claude_env()), Some("/bin/sh"), "{}", q);
    }
}

#[test]
fn any_one_claude_marker_is_enough() {
    let a = args("show -gv default-shell");
    assert_eq!(answer(&a, PWSH, Some("claude"), &env_of(&[("CLAUDECODE", "1")])), Some("/bin/sh"));
    assert_eq!(answer(&a, PWSH, Some("claude"), &env_of(&[("CLAUDE_CODE_ENTRYPOINT", "cli")])), Some("/bin/sh"));
    assert_eq!(answer(&a, PWSH, Some("claude"), &env_of(&[("AI_AGENT", "claude-code_2-1-400_harness")])), Some("/bin/sh"));
}

#[test]
fn ordinary_clients_hear_the_real_shell() {
    let a = args("show-options -gv default-shell");
    // No markers, no Claude parent: a user, a script, a plugin.
    assert_eq!(answer(&a, PWSH, Some("pwsh"), &env_of(&[])), None);
    // A script run by Claude Code's shell tool: markers inherited, but the
    // parent is the shell, so `$(tmux show -gv default-shell)` stays spawnable.
    assert_eq!(answer(&a, PWSH, Some("bash"), &claude_env()), None);
    assert_eq!(answer(&a, PWSH, Some("pwsh"), &claude_env()), None);
    // Parent named claude but none of Claude Code's markers.
    assert_eq!(answer(&a, PWSH, Some("claude"), &env_of(&[("CLAUDECODE", "0")])), None);
    assert_eq!(answer(&a, PWSH, Some("claude"), &env_of(&[("AI_AGENT", "other-agent")])), None);
    // Parent unknown.
    assert_eq!(answer(&a, PWSH, None, &claude_env()), None);
}

#[test]
fn other_queries_are_untouched_even_for_claude() {
    for q in ["show-options -g default-shell", "show -g", "show -gv default-command",
              "show -gv focus-events", "show -wv default-shell", "show -pv default-shell",
              "show -gv default-shell status", "display-message -p #{default-shell}",
              "set -g default-shell /bin/sh", "show -gv"] {
        assert_eq!(answer(&args(q), PWSH, Some("claude"), &claude_env()), None, "{}", q);
    }
}

#[test]
fn opt_out_restores_the_real_shell() {
    let a = args("show -gv default-shell");
    for v in ["0", "off", "false", "no", " OFF "] {
        let env = env_of(&[("AI_AGENT", "claude-code_2-1-346_harness"), (OPT_OUT_ENV, v)]);
        assert_eq!(answer(&a, PWSH, Some("claude"), &env), None, "{}", v);
    }
    // Any other value leaves it on.
    let env = env_of(&[("AI_AGENT", "claude-code_2-1-346_harness"), (OPT_OUT_ENV, "1")]);
    assert_eq!(answer(&a, PWSH, Some("claude"), &env), Some("/bin/sh"));
}

#[test]
fn a_posix_value_is_left_alone() {
    let a = args("show -gv default-shell");
    assert_eq!(answer(&a, "/usr/bin/zsh\n", Some("claude"), &claude_env()), None);
    assert!(looks_posix("/bin/sh"));
    assert!(looks_posix("/usr/local/bin/bash"));
    assert!(!looks_posix("C:\\Program Files\\Git\\bin\\bash.exe"));
    assert!(!looks_posix("/c/Program Files/Git/bin/bash.exe"));
    assert!(!looks_posix("pwsh.exe"));
    assert!(!looks_posix(""));
}
