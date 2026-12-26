// Issue #1217: rename-session could get its own server killed.
//
// Every psmux command first reaps a server older than ORPHAN_REAP_MIN_AGE that
// this data dir claims and no `.port` names. The rename removed the old base's
// `.port` before it wrote the new one, so a command that read the registry in
// between terminated the server being renamed. These tests drive
// move_session_registry_with and read the registry after each of its steps
// with the reaper's own reader.

use super::*;

/// A private PSMUX_DATA_DIR for one test, under the shared env lock.
struct DataDir {
    old: Option<std::ffi::OsString>,
    dir: std::path::PathBuf,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl DataDir {
    fn new(tag: &str) -> Self {
        let lock = crate::util::lock_test_env();
        let dir = std::env::temp_dir().join(format!("psmux_issue1217_{}_{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = std::env::var_os("PSMUX_DATA_DIR");
        std::env::set_var("PSMUX_DATA_DIR", &dir);
        DataDir { old, dir, _lock: lock }
    }
}

impl Drop for DataDir {
    fn drop(&mut self) {
        match self.old.take() {
            Some(v) => std::env::set_var("PSMUX_DATA_DIR", v),
            None => std::env::remove_var("PSMUX_DATA_DIR"),
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The registry entries a server writes for session `base`.
fn register(base: &str, port: u16) {
    std::fs::write(crate::paths::port_file(base), port.to_string()).unwrap();
    std::fs::write(crate::paths::key_file(base), "key").unwrap();
    write_session_id_file(base, 7);
    write_session_pid_file(base, std::process::id());
}

fn read(path: String) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn a_port_names_the_server_after_every_step_of_a_rename() {
    let data = DataDir::new("rename");
    register("seat", 41001);
    let mut steps = Vec::new();
    move_session_registry_with("seat", "aside", 41001, "key", 7, |step| {
        let (ports, pids) = read_tracked_registry(&data.dir);
        assert!(ports.contains(&41001), "BUG #1217: no .port names the server after '{}'", step);
        assert!(pids.contains(&std::process::id()), "BUG #1217: no tracked .pid names the server after '{}'", step);
        steps.push(step.to_string());
    });
    assert_eq!(steps, ["new key, sid and pid", "new port", "old port removed", "old key, sid and pid removed"]);
    assert_eq!(read(crate::paths::port_file("aside")), "41001");
    assert_eq!(read(crate::paths::key_file("aside")), "key");
    assert_eq!(read(crate::paths::sid_file("aside")), "7");
    for path in [
        crate::paths::port_file("seat"),
        crate::paths::key_file("seat"),
        crate::paths::sid_file("seat"),
        crate::paths::pid_file("seat"),
    ] {
        assert!(!std::path::Path::new(&path).exists(), "the old base's {} is left behind", path);
    }
}

#[test]
#[cfg(windows)]
fn a_case_only_rename_keeps_its_own_files() {
    // On the case-insensitive data dir "Seat" and "seat" are one set of files
    // (#774): removing the old base after writing the new one would delete them.
    let data = DataDir::new("case");
    register("Seat", 41002);
    move_session_registry_with("Seat", "seat", 41002, "key", 7, |step| {
        assert!(read_tracked_registry(&data.dir).0.contains(&41002), "no .port names the server after '{}'", step);
    });
    assert_eq!(stored_file_name(&crate::paths::port_file("seat")).as_deref(), Some("seat.port"));
    assert_eq!(read(crate::paths::port_file("seat")), "41002");
    assert_eq!(read(crate::paths::key_file("seat")), "key");
    assert_eq!(read(crate::paths::sid_file("seat")), "7");
    assert!(std::path::Path::new(&crate::paths::pid_file("seat")).exists(), "the .pid went with the old spelling");
}

#[test]
#[cfg(windows)]
fn a_case_only_rename_keeps_its_files_when_the_old_port_is_gone() {
    // A .port can be missing for a moment (a claim renames it away first), and
    // then nothing tells the two spellings apart before the new files exist.
    let data = DataDir::new("case_gone");
    register("Seat", 41003);
    std::fs::remove_file(crate::paths::port_file("Seat")).unwrap();
    move_session_registry_with("Seat", "seat", 41003, "key", 7, |_| {});
    let _ = &data;
    assert_eq!(stored_file_name(&crate::paths::port_file("seat")).as_deref(), Some("seat.port"));
    assert_eq!(read(crate::paths::port_file("seat")), "41003");
    assert_eq!(read(crate::paths::key_file("seat")), "key");
}

#[test]
#[cfg(windows)]
fn a_case_only_rename_from_a_third_spelling_keeps_its_files() {
    // Files stored as "SEAT" while the server calls itself "Seat" (a spelling
    // heal that failed) are still the files "seat" lands on.
    let data = DataDir::new("case_third");
    register("SEAT", 41004);
    move_session_registry_with("Seat", "seat", 41004, "key", 7, |_| {});
    let _ = &data;
    assert_eq!(stored_file_name(&crate::paths::port_file("seat")).as_deref(), Some("seat.port"));
    assert_eq!(read(crate::paths::port_file("seat")), "41004");
}

#[test]
#[cfg(windows)]
fn a_standby_being_claimed_stays_tracked_while_its_client_lives() {
    // A client claims a standby by renaming its .port to
    // <base>.claiming.<client pid> (main.rs) and only then asks it to take the
    // new name: until the new .port exists, the claim file is its only entry.
    let data = DataDir::new("claiming");
    std::fs::write(data.dir.join(format!("__warm__.claiming.{}", std::process::id())), "41005").unwrap();
    // No process has this pid: a claim whose client died is no claim.
    std::fs::write(data.dir.join("__warm__.claiming.4294967292"), "41006").unwrap();
    let (ports, _) = read_tracked_registry(&data.dir);
    assert!(ports.contains(&41005), "BUG #1217: a standby mid-claim has no registry entry");
    assert!(!ports.contains(&41006), "a dead client's claim file keeps an orphan alive");
}

#[test]
fn a_scan_that_listed_the_old_port_before_a_rename_still_finds_the_server() {
    // The reaper lists the data dir, then reads each file. A rename between the
    // two leaves a listing without the new .port and an old .port that is gone.
    let data = DataDir::new("scan");
    register("seat", 41007);
    let mut moved = false;
    let tracked = settled_tracked_registry(&data.dir, |path| {
        if !moved && path.file_name().is_some_and(|name| name == "seat.port") {
            moved = true;
            move_session_registry("seat", "aside", 41007, "key", 7);
        }
        std::fs::read_to_string(path)
    });
    assert!(moved, "the scan never read seat.port");
    let (ports, _) = tracked.expect("a scan after the rename settles");
    assert!(ports.contains(&41007), "BUG #1217: a rename between the listing and the read hid the server");
}

#[cfg(windows)]
#[test]
fn a_scan_that_listed_a_claim_before_it_ended_still_finds_the_server() {
    // The claiming client removes its claim once the server's new .port is
    // there: a scan that listed only the claim finds nothing to read.
    let data = DataDir::new("claimscan");
    let claim = data.dir.join(format!("__warm__.claiming.{}", std::process::id()));
    std::fs::write(&claim, "41008").unwrap();
    let mut ended = false;
    let tracked = settled_tracked_registry(&data.dir, |path| {
        if !ended && path == claim.as_path() {
            ended = true;
            register("seat", 41008);
            std::fs::remove_file(&claim).unwrap();
        }
        std::fs::read_to_string(path)
    });
    assert!(ended, "the scan never read the claim");
    let (ports, _) = tracked.expect("a scan after the claim settles");
    assert!(ports.contains(&41008), "BUG #1217: a claim ending between the listing and the read hid the server");
}

#[test]
fn a_registry_that_keeps_moving_is_not_trusted() {
    let data = DataDir::new("moving");
    register("seat", 41009);
    // Every scan finds the session renamed away just as it reads its .port.
    let (mut name, mut moves) = (String::from("seat"), 0);
    let tracked = settled_tracked_registry(&data.dir, |path| {
        if path.file_name().and_then(|f| f.to_str()) == Some(format!("{name}.port").as_str()) {
            let next = format!("s{moves}");
            move_session_registry(&name, &next, 41009, "key", 7);
            name = next;
            moves += 1;
        }
        std::fs::read_to_string(path)
    });
    assert_eq!(moves, 3, "three scans, each meeting a rename");
    assert!(tracked.is_none(), "a registry still moving after three scans was trusted");
}

#[cfg(windows)]
#[test]
fn a_claim_whose_pid_now_runs_another_program_tracks_nothing() {
    use std::os::windows::process::CommandExt;
    // A client that died mid-claim leaves its claim; Windows then gives its pid
    // to any program.
    let data = DataDir::new("reused");
    let mut other = std::process::Command::new("ping")
        .args(["-n", "30", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .unwrap();
    std::fs::write(data.dir.join(format!("__warm__.claiming.{}", other.id())), "41010").unwrap();
    let (ports, _) = read_tracked_registry(&data.dir);
    let _ = other.kill();
    let _ = other.wait();
    assert!(!ports.contains(&41010), "a claim whose pid runs ping.exe kept its port tracked");
}

#[cfg(windows)]
#[test]
fn a_case_only_rename_keeps_its_files_when_their_names_cannot_be_looked_up() {
    // The stored-name lookup refuses a path with a `?`, such as a verbatim data
    // dir's (`\\?\C:\...`).
    let data = DataDir::new("verbatim");
    std::env::set_var("PSMUX_DATA_DIR", format!(r"\\?\{}", data.dir.display()));
    register("seat", 41011);
    move_session_registry("seat", "Seat", 41011, "key", 7);
    let (ports, _) = read_tracked_registry(&data.dir);
    assert!(ports.contains(&41011), "a case-only rename deleted the files it wrote");
}

#[cfg(windows)]
#[test]
fn a_case_only_rename_of_a_non_ascii_name_keeps_its_files() {
    // The data dir folds "É" and "é" to one file too, by rules no ASCII
    // comparison follows; on a verbatim path no name lookup can tell either.
    let data = DataDir::new("accent");
    std::env::set_var("PSMUX_DATA_DIR", format!(r"\\?\{}", data.dir.display()));
    register("Étage", 41012);
    move_session_registry("Étage", "étage", 41012, "key", 7);
    let (ports, _) = read_tracked_registry(&data.dir);
    assert!(ports.contains(&41012), "a case-only rename of a non-ASCII name deleted the files it wrote");
}

#[cfg(windows)]
#[test]
fn a_rename_whose_new_port_cannot_be_written_keeps_the_old_one() {
    let data = DataDir::new("unwritable");
    register("seat", 41013);
    let new_port = crate::paths::port_file("aside");
    std::fs::write(&new_port, "1").unwrap();
    let mut perms = std::fs::metadata(&new_port).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&new_port, perms.clone()).unwrap();
    move_session_registry("seat", "aside", 41013, "key", 7);
    let (ports, _) = read_tracked_registry(&data.dir);
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(&new_port, perms).unwrap();
    assert!(ports.contains(&41013), "the rename removed the only .port naming the server");
}

#[test]
fn a_scan_that_listed_a_claim_whose_client_has_exited_still_finds_the_server() {
    // A client can finish its claim and exit between the listing and the read:
    // its pid is no longer running, and its claim file is gone.
    let data = DataDir::new("claimexit");
    let claim = data.dir.join("__warm__.claiming.4294967292");
    std::fs::write(&claim, "41014").unwrap();
    let mut ended = false;
    let tracked = settled_tracked_registry(&data.dir, |path| {
        if !ended && path == claim.as_path() {
            ended = true;
            register("seat", 41014);
            std::fs::remove_file(&claim).unwrap();
        }
        std::fs::read_to_string(path)
    });
    assert!(ended, "BUG #1217: the scan dropped the claim without reading it");
    let (ports, _) = tracked.expect("a scan after the claim settles");
    assert!(ports.contains(&41014), "BUG #1217: a claim ending between the listing and the read hid the server");
}

#[test]
fn a_scan_that_found_a_port_being_deleted_still_finds_the_server() {
    // Windows refuses to open a file whose delete is pending while another
    // handle holds it (CounterLock measured it): a rename's removal of the old
    // .port can look like that to the reaper's read.
    let data = DataDir::new("pending");
    register("seat", 41015);
    let mut refused = false;
    let tracked = settled_tracked_registry(&data.dir, |path| {
        if !refused && path.file_name().is_some_and(|name| name == "seat.port") {
            refused = true;
            move_session_registry("seat", "aside", 41015, "key", 7);
            return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        }
        std::fs::read_to_string(path)
    });
    assert!(refused, "the scan never read seat.port");
    let (ports, _) = tracked.expect("a scan after the delete settles");
    assert!(ports.contains(&41015), "BUG #1217: a .port being deleted hid the server");
}

#[test]
fn a_claimed_standby_leaves_no_files_under_its_old_name() {
    // A claim renames the standby's .port away first, so its other files are
    // what tells the two names apart.
    let data = DataDir::new("claimed");
    register("__warm__", 41016);
    std::fs::remove_file(crate::paths::port_file("__warm__")).unwrap();
    move_session_registry("__warm__", "seat", 41016, "key", 7);
    let _ = &data;
    assert_eq!(read(crate::paths::port_file("seat")), "41016");
    for path in [crate::paths::key_file("__warm__"), crate::paths::sid_file("__warm__"), crate::paths::pid_file("__warm__")] {
        assert!(!std::path::Path::new(&path).exists(), "the claimed standby left {} behind", path);
    }
}

#[cfg(windows)]
#[test]
fn a_claim_read_just_before_its_client_exits_still_finds_the_server() {
    use std::os::windows::process::CommandExt;
    // The client can end its claim and exit right after the scan read the
    // file, and the listing can have missed the new .port.
    let data = DataDir::new("claimlate");
    let bin = data.dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let client = bin.join("psmux.exe");
    let ping = std::path::Path::new(&std::env::var_os("SystemRoot").unwrap()).join(r"System32\PING.EXE");
    std::fs::copy(ping, &client).unwrap();
    let mut child = std::process::Command::new(&client)
        .args(["-n", "30", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .unwrap();
    let claim = data.dir.join(format!("__warm__.claiming.{}", child.id()));
    std::fs::write(&claim, "41017").unwrap();
    let mut ended = false;
    let tracked = settled_tracked_registry(&data.dir, |path| {
        let body = std::fs::read_to_string(path);
        if !ended && path == claim.as_path() {
            ended = true;
            std::fs::remove_file(&claim).unwrap();
            let _ = child.kill();
            let _ = child.wait();
        }
        body
    });
    assert!(ended, "the scan never read the claim");
    let (ports, _) = tracked.expect("a scan with no move settles");
    assert!(ports.contains(&41017), "BUG #1217: a claim whose client exited just after the read hid the server");
}
