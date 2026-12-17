// r27 (#798): what the shared server runs from a line on a session's
// listener, besides the CLI's own routes (src/server/shared/router.rs,
// moves.rs, refused.rs, dispatch.rs). Pure: no server.
//
// * `new-session`: the startup config's job, a sourced file, an if-shell
//   branch and a script's TCP line all send it there. It was refused, so a
//   config's `new-session -d -s cfg` was `unknown command: new-session` in
//   config-warnings.log and no session was made (tmux makes it).
// * `link-window` / `unlink-window` within one session run the default
//   mode's arms (copied); a link naming another session stays refused.

use crate::server::shared::router;
use crate::types::{AppState, CtrlReq};

#[test]
fn new_session_on_a_listener_is_served_by_every_name() {
    for name in ["new-session", "new"] {
        assert!(router::is_supported(name), "{name}");
    }
    assert_eq!(router::first_unsupported("new-session -d -s cfg"), None);
    assert_eq!(router::first_unsupported("new -d"), None);
    // an if-shell branch that makes a session (#734's guarded creation)
    assert_eq!(
        router::first_unsupported("if-shell 'exit 0' \"new-session -d -P -F '#S' -s team\" 'display-message -p NO'"),
        None
    );
    // a list after it runs too
    assert_eq!(router::first_unsupported("new-session -d -s a ; display-message -p CREATED"), None);
}

#[test]
fn link_and_unlink_window_are_served_and_the_rest_stays_refused() {
    for name in ["link-window", "linkw", "unlink-window", "unlinkw"] {
        assert!(router::is_supported(name), "{name}");
    }
    for name in ["lock-server", "lock-client", "suspend-client", "attach-session", "start-server"] {
        assert!(!router::is_supported(name), "{name}");
    }
    assert_eq!(router::first_unsupported("linkw -d ; lock-server"), Some("lock-server".into()));
}

#[test]
fn a_link_or_unlink_request_is_no_longer_a_refusal() {
    // A served request never reaches the refusal: its old name there would
    // only hide a regression that sent it back.
    let (tx, _rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let link = CtrlReq::LinkWindowReq {
        src: None, dst: None, detach: false, kill: false, after: false, before: false, resp: tx.clone(),
    };
    assert_eq!(crate::server::shared::refused::command_name(&link), Some("this command"));
    let unlink = CtrlReq::UnlinkWindowReq { target: None, resp: tx };
    assert_eq!(crate::server::shared::refused::command_name(&unlink), Some("this command"));
}

#[test]
fn a_link_naming_another_live_session_is_refused_one_in_its_own_session_is_not() {
    let _env = crate::util::lock_test_env();
    struct RestoreDataDir(Option<std::ffi::OsString>, std::path::PathBuf);
    impl Drop for RestoreDataDir {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => std::env::set_var("PSMUX_DATA_DIR", v),
                None => std::env::remove_var("PSMUX_DATA_DIR"),
            }
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }
    let dir = std::env::temp_dir().join(format!("psmux_r27_link_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    let _restore = RestoreDataDir(std::env::var_os("PSMUX_DATA_DIR"), dir.clone());
    std::env::set_var("PSMUX_DATA_DIR", &dir);
    // session B of the server is live (its registry file exists)
    std::fs::write(dir.join("B.port"), "0").unwrap();

    // the line runs in session A (no namespace)
    let app = AppState::new("A".to_string());
    let link = |src: Option<&str>, dst: Option<&str>| {
        let (tx, _rx) = std::sync::mpsc::channel::<Result<(), String>>();
        CtrlReq::LinkWindowReq {
            src: src.map(str::to_string),
            dst: dst.map(str::to_string),
            detach: false, kill: false, after: false, before: false, resp: tx,
        }
    };
    let cross = |req: &CtrlReq| crate::server::shared::moves::cross_session_name(&app, req);
    // within the session: served by the copied arm
    assert_eq!(cross(&link(None, None)), None);
    assert_eq!(cross(&link(Some(":0"), Some(":5"))), None);
    assert_eq!(cross(&link(Some("1"), None)), None);
    // either end in session B: one window shown by two sessions, stage 3
    assert_eq!(cross(&link(Some("B:0"), None)), Some("link-window"));
    assert_eq!(cross(&link(None, Some("=B:3"))), Some("link-window"));
    // a session that does not exist is the arm's own "can't find" error
    assert_eq!(cross(&link(Some("nosuch:0"), None)), None);
}

// tmux runs the startup config once per server (cfg.c start_cfg): a later
// session of the shared server reads it again for its options and bindings,
// but does not start its run-shell lines again.
#[test]
fn a_later_sessions_config_read_marks_run_shell_skipped_only_while_it_reads() {
    use crate::server::shared::{config_run_shell_skipped, read_config_again, reading_config_again};
    assert!(!reading_config_again());
    let inside = read_config_again(|| (reading_config_again(), config_run_shell_skipped()));
    // the flag is up while the config is read...
    assert!(inside.0);
    // ...but outside the shared server nothing is ever skipped
    assert!(!inside.1, "a per session server runs every config run-shell");
    // and it is down again after the read, a panic included
    assert!(!reading_config_again());
    let _ = std::panic::catch_unwind(|| read_config_again(|| panic!("read failed")));
    assert!(!reading_config_again());
    assert!(!config_run_shell_skipped());
}
