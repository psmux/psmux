// Issue #1152: `new-session -c <missing dir>` started the session in the
// caller's folder, while `new-window -c` and `split-window -c` with the same
// missing folder started in home. tmux starts all of them in home (spawn.c:
// chdir to the requested directory, else home, else `/`), at exit 0.
//
// MEASURED on master 05764f18 in a clean Windows 11 VM, caller folder
// C:\vmfarm-work\<id>\callerdir, home C:\Users\psmuxtest:
//
//   new-session -d -c C:\definitely-not-here-r24fmt\sub   -> callerdir
//   same, first server of a fresh -L namespace            -> callerdir
//   new-window  -c C:\definitely-not-here-r24fmt\sub      -> C:\Users\psmuxtest
//   split-window -c C:\definitely-not-here-r24fmt\sub     -> C:\Users\psmuxtest
//
// The server did `set_current_dir(dir).ok()`, which fails quietly for a
// missing folder and leaves the server (and its first pane) where it was
// started. session_start_dir is what every new-session route now resolves
// the directory through.

use crate::util::{session_start_dir, usable_start_dir};
use std::path::PathBuf;

fn home() -> PathBuf {
    PathBuf::from(crate::paths::home_dir())
}

#[test]
fn an_existing_directory_is_kept() {
    let dir = std::env::temp_dir();
    assert_eq!(session_start_dir(dir.to_str().unwrap()), Some(dir));
}

#[test]
fn a_missing_directory_falls_back_to_home() {
    let missing = std::env::temp_dir().join("psmux-i1152-definitely-not-here").join("sub");
    assert!(!missing.exists());
    assert_eq!(session_start_dir(missing.to_str().unwrap()), Some(home()));
}

#[test]
fn a_missing_directory_lands_where_new_window_lands() {
    // new-window, split-window and respawn-pane resolve -c through
    // usable_start_dir; new-session must agree with them.
    let missing = r"C:\psmux-i1152-nope\sub";
    assert_eq!(session_start_dir(missing), usable_start_dir(missing));
}

#[test]
fn a_file_is_not_a_start_directory() {
    let file = std::env::temp_dir().join(format!("psmux-i1152-{}.txt", std::process::id()));
    std::fs::write(&file, b"x").unwrap();
    let got = session_start_dir(file.to_str().unwrap());
    let _ = std::fs::remove_file(&file);
    assert_eq!(got, Some(home()));
}
