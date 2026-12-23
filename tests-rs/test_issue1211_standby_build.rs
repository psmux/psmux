// Issue #1211: a standby outlives an upgrade, and `new-session` turned the old
// build's standby into the new session. A client claims only its own build.
use super::*;

const NEW: &str = "psmux 3.4.0 (aaaaaaa 2026-10-13)";
const OLD: &str = "psmux 3.3.9 (bbbbbbb 2026-09-01)";

#[test]
fn the_same_build_is_claimed() {
    let line = standby_build_line(42, NEW);
    assert!(standby_build_matches_in(Some("42:133"), Some(&line), NEW));
    assert!(standby_build_matches_in(Some("42"), Some(&format!("{}\r\n", line)), NEW));
}

#[test]
fn another_build_is_not_claimed() {
    assert!(!standby_build_matches_in(Some("42:133"), Some(&standby_build_line(42, OLD)), NEW));
}

#[test]
fn a_standby_from_before_the_file_is_not_claimed() {
    assert!(!standby_build_matches_in(Some("42:133"), None, NEW));
    assert!(!standby_build_matches_in(Some("42:133"), Some(""), NEW));
}

#[test]
fn a_file_left_by_an_earlier_standby_vouches_for_nobody() {
    // 41 was of this build and died; 42 is an older build that wrote no file.
    assert!(!standby_build_matches_in(Some("42:133"), Some(&standby_build_line(41, NEW)), NEW));
}

#[test]
fn no_pid_is_no_match() {
    assert!(!standby_build_matches_in(None, Some(&standby_build_line(42, NEW)), NEW));
    assert!(!standby_build_matches_in(Some("junk"), Some(&standby_build_line(42, NEW)), NEW));
}

#[test]
fn the_orphan_sweep_knows_the_file() {
    assert!(ORPHAN_REGISTRY_EXTS.contains(&"build"));
}
