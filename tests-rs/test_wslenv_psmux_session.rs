//! A WSL shell in a pane must see PSMUX_SESSION.
//!
//! WSL passes a Windows variable to Linux only when WSLENV names it, so the
//! pane's WSLENV gains PSMUX_SESSION. Measured before the change: with
//! PSMUX_SESSION=1 and no WSLENV entry,
//! `wsl -e sh -c 'echo [$PSMUX_SESSION]'` printed `[]`; with WSLENV=PSMUX_SESSION
//! it printed `[1]`.

use super::*;

#[test]
fn wslenv_unset_or_empty_gets_the_name() {
    assert_eq!(wslenv_with_name(None, "PSMUX_SESSION"), "PSMUX_SESSION");
    assert_eq!(wslenv_with_name(Some(""), "PSMUX_SESSION"), "PSMUX_SESSION");
}

#[test]
fn wslenv_keeps_existing_entries_and_trailing_colon() {
    // Windows Terminal's own value, trailing colon included.
    assert_eq!(
        wslenv_with_name(Some("WT_SESSION:WT_PROFILE_ID:"), "PSMUX_SESSION"),
        "WT_SESSION:WT_PROFILE_ID:PSMUX_SESSION"
    );
    assert_eq!(
        wslenv_with_name(Some("USERPROFILE/p:GOPATH/l"), "PSMUX_SESSION"),
        "USERPROFILE/p:GOPATH/l:PSMUX_SESSION"
    );
}

#[test]
fn wslenv_already_listing_the_name_is_left_alone() {
    // The user's own flags win.
    assert_eq!(wslenv_with_name(Some("PSMUX_SESSION/u"), "PSMUX_SESSION"), "PSMUX_SESSION/u");
    assert_eq!(wslenv_with_name(Some("FOO:psmux_session"), "PSMUX_SESSION"), "FOO:psmux_session");
}

#[test]
fn wslenv_a_longer_name_is_not_a_match() {
    assert_eq!(
        wslenv_with_name(Some("PSMUX_SESSION_NAME"), "PSMUX_SESSION"),
        "PSMUX_SESSION_NAME:PSMUX_SESSION"
    );
}

fn wslenv_of(builder: &CommandBuilder) -> Option<String> {
    builder.get_env("WSLENV").and_then(|v| v.to_str()).map(str::to_string)
}

#[test]
fn pane_env_lists_psmux_session_in_wslenv() {
    let mut b = CommandBuilder::new("pwsh.exe");
    b.env("WSLENV", "WT_SESSION:WT_PROFILE_ID:");
    set_tmux_env(&mut b, 3, Some(4242), None, "work", false, false);
    assert_eq!(wslenv_of(&b).as_deref(), Some("WT_SESSION:WT_PROFILE_ID:PSMUX_SESSION"));
    assert_eq!(b.get_env("PSMUX_SESSION").and_then(|v| v.to_str()), Some("work"));

    let mut bare = CommandBuilder::new("pwsh.exe");
    bare.env_remove("WSLENV");
    set_tmux_env(&mut bare, 3, Some(4242), None, "work", false, false);
    assert_eq!(wslenv_of(&bare).as_deref(), Some("PSMUX_SESSION"));
}

#[test]
fn pane_env_set_twice_lists_the_name_once() {
    // A respawn or a warm spare claimed into another session sets the pane
    // environment again on the same builder.
    let mut b = CommandBuilder::new("pwsh.exe");
    b.env("WSLENV", "FOO");
    set_tmux_env(&mut b, 1, Some(4242), None, "a", false, false);
    set_tmux_env(&mut b, 1, Some(4242), None, "b", false, false);
    assert_eq!(wslenv_of(&b).as_deref(), Some("FOO:PSMUX_SESSION"));
}
