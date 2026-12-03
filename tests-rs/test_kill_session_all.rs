// kill-session -a (cmd-kill-session.c, cmd_kill_session_all): every session
// of the namespace but the kept one; -f keeps only sessions where the filter
// expands true (format_true).

use super::*;

fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn others_exclude_the_kept_one() {
    assert_eq!(other_session_bases(&names(&["A", "B", "C"]), "B", None), names(&["A", "C"]));
}

#[test]
fn others_exclude_the_running_server_too() {
    // The server running the command ends itself after it answered.
    assert_eq!(other_session_bases(&names(&["A", "B", "C"]), "B", Some("A")), names(&["C"]));
}

#[test]
fn others_never_include_a_warm_standby() {
    let got = other_session_bases(&names(&["x__A", "x____warm__", "x__B"]), "x__A", None);
    assert_eq!(got, names(&["x__B"]));
}

#[test]
fn kept_is_the_only_session() {
    assert!(other_session_bases(&names(&["A"]), "A", Some("A")).is_empty());
}

#[test]
fn format_true_is_tmux_format_true() {
    assert!(!format_value_true(""));
    assert!(!format_value_true("0"));
    assert!(format_value_true("1"));
    assert!(format_value_true("00"));
    assert!(format_value_true("no"));
}

#[test]
fn kill_other_sessions_on_an_empty_namespace_ends_nothing() {
    let _env = crate::util::lock_test_env();
    let dir = std::env::temp_dir().join(format!("psmux_kill_all_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let old = std::env::var_os("PSMUX_DATA_DIR");
    std::env::set_var("PSMUX_DATA_DIR", &dir);
    let ended = kill_other_sessions(Some("nobody"), "nobody__A", None, None);
    match old {
        Some(v) => std::env::set_var("PSMUX_DATA_DIR", v),
        None => std::env::remove_var("PSMUX_DATA_DIR"),
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(ended.is_empty());
}
