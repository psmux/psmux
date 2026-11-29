// A default-shell that names no program falls back to psmux's own default
// shell instead of failing the spawn. tmux replaces a default-shell that fails
// checkshell with _PATH_BSHELL (spawn.c, tmux 3.8), so a pane never fails to
// start over it; psmux made new-session, new-window and split-window fail with
// "spawn shell error: CreateProcessW `bash -l` ... cannot find the file".

use super::*;

const MISSING: &str = "psmux-no-such-shell-7c1e";

fn program_of(b: &CommandBuilder) -> String {
    b.get_argv().first().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

#[test]
fn a_default_shell_that_names_no_program_gets_the_default_shell() {
    let fallback = build_default_shell(MISSING, false, false);
    let default = build_command(None, false, false);
    assert_eq!(program_of(&fallback), program_of(&default), "the missing shell is replaced by the default shell");
    assert_eq!(fallback.get_argv(), default.get_argv());
    // A missing absolute path, and a missing program with arguments, too.
    let path = build_default_shell(r"C:\psmux-no-such-dir\bash.exe", false, false);
    assert_eq!(program_of(&path), program_of(&default));
    let with_args = build_default_shell(&format!("{MISSING} -l"), false, false);
    assert_eq!(program_of(&with_args), program_of(&default));
}

#[test]
fn a_default_shell_that_exists_is_kept() {
    // cmd.exe is on every Windows machine.
    let b = build_default_shell("cmd.exe", false, false);
    assert!(program_of(&b).to_ascii_lowercase().ends_with("cmd.exe"), "got {}", program_of(&b));
    assert!(default_shell_resolves("cmd"));
    assert!(!default_shell_resolves(MISSING));
}

#[test]
fn the_rehome_dialect_follows_the_shell_the_pane_really_runs() {
    // A missing bash pane runs the default shell, so it must not get the POSIX
    // re-home snippet typed into PowerShell.
    let platform = if cfg!(windows) { RehomeSyntax::PowerShell } else { RehomeSyntax::Posix };
    assert_eq!(rehome_syntax_for_pane_shell(r"C:\psmux-no-such-dir\bash.exe"), platform);
    assert_eq!(rehome_syntax_for_pane_shell("cmd"), RehomeSyntax::Cmd);
    assert_eq!(rehome_syntax_for_pane_shell(""), platform);
}

#[test]
fn the_window_is_named_after_the_shell_that_runs() {
    // A missing default-shell runs the default shell, so the initial window
    // name is the default shell's, not the configured name, before
    // automatic-rename ever looks at the pane.
    let fallback = default_shell_name(None, Some(MISSING));
    let default = default_shell_name(None, None);
    assert_eq!(fallback, default, "a missing default-shell names the window after the default shell");
    assert_ne!(fallback, MISSING);
    // A shell that exists keeps its own name.
    assert_eq!(default_shell_name(None, Some("cmd.exe")).to_ascii_lowercase(), "cmd");
}
