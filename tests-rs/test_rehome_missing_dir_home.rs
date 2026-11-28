//! A claimed spare asked for a `-c` directory it cannot enter goes to the
//! home directory, as a cold spawn does (usable_start_dir) and as tmux does
//! (spawn.c falls back to $HOME when chdir fails). It used to be sent a `cd`
//! to the missing directory, which failed, so the pane stayed in the server's
//! own working directory.

use super::*;

#[test]
fn an_existing_directory_is_kept_as_given() {
    let d = std::env::temp_dir();
    let s = d.to_string_lossy().into_owned();
    assert_eq!(rehome_target(&s).as_deref(), Some(s.as_str()));
}

#[test]
fn a_missing_directory_goes_home() {
    let home = crate::paths::home_dir();
    if home.is_empty() || !std::path::Path::new(&home).is_dir() {
        eprintln!("skip: no usable home directory here");
        return;
    }
    let missing = std::env::temp_dir().join("psmux-rehome-no-such-dir-1115").join("deeper");
    let _ = std::fs::remove_dir_all(missing.parent().unwrap());
    assert_eq!(rehome_target(&missing.to_string_lossy()).as_deref(), Some(home.as_str()));
}

#[test]
fn the_rule_is_the_cold_spawn_rule() {
    let missing = std::env::temp_dir().join("psmux-rehome-no-such-dir-1115b");
    let m = missing.to_string_lossy().into_owned();
    assert_eq!(
        rehome_target(&m),
        crate::util::usable_start_dir(&m).map(|p| p.to_string_lossy().into_owned())
    );
}

#[cfg(windows)]
#[test]
fn a_unc_directory_goes_home_like_a_cold_spawn() {
    let home = crate::paths::home_dir();
    if home.is_empty() || !std::path::Path::new(&home).is_dir() {
        return;
    }
    assert_eq!(rehome_target(r"\\wsl.localhost\Ubuntu\home").as_deref(), Some(home.as_str()));
}
