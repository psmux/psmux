//! The Ctrl+C boot-window guard (issue #579) must not count a fresh VT bridge
//! that a live process of its own started.
//!
//! Regression under test: bounded by age alone, the guard still took ANY
//! bridge that started within 10 s anywhere on the machine for the pane's
//! booting WSL.  A `git fetch` over SSH starts an `ssh.exe` that lives 2 to
//! 4 s, and a `wsl` or `ssh` typed in another pane or window is as fresh.
//! While one was that young, every childless pane lost its interrupt: the
//! router stripped ENABLE_PROCESSED_INPUT and delivered only the raw 0x03,
//! which a pwsh inside `Start-Sleep` ignores (measured: 1 `send-keys C-c` in
//! 24 on a machine that pulls a repository over SSH once a minute, with an
//! `ssh.exe` 2986 ms old).
//!
//! The discriminator is the bridge's own parent.  The guard is for a bridge
//! no pane-scoped check can attribute; a bridge whose parent is alive, is no
//! younger than it and is not `wslservice` was started by that parent, and
//! that parent is not in the asking pane (the descendant BFS runs first and
//! would have found the bridge).  Everything else stays counted: a bridge
//! under `wslservice`, a bridge whose parent has exited, and one whose
//! parent cannot be told from a recycled pid.
use super::*;
use std::collections::HashMap;
use std::time::Duration;

const WINDOW: Duration = BRIDGE_BOOT_WINDOW;

fn row(pid: u32, ppid: u32, name: &str) -> ProcRowT {
    (pid, ppid, name.to_string())
}

/// A clock that knows exactly the pids it was given; everything else is
/// unknown (unqueryable or gone).
fn clock(times: &[(u32, u64)]) -> impl FnMut(u32) -> Option<u64> {
    let map: HashMap<u32, u64> = times.iter().copied().collect();
    move |pid| map.get(&pid).copied()
}

/// Ages in milliseconds for exactly the pids given; everything else has no
/// readable creation time.
fn ages(ms: &[(u32, u64)]) -> impl FnMut(u32) -> Option<Duration> {
    let map: HashMap<u32, u64> = ms.iter().copied().collect();
    move |pid| map.get(&pid).map(|m| Duration::from_millis(*m))
}

// The machine of the measurement: a polling script's pwsh runs git, and git
// runs ssh.  The resident WSL service sits beside them.
const SERVICES: u32 = 984;
const WSLSERVICE: u32 = 3988;
const POLL_PWSH: u32 = 6100;
const GIT: u32 = 8596;
const SSH: u32 = 13848;

fn git_over_ssh_table() -> Vec<ProcRowT> {
    vec![
        row(4, 0, "system"),
        row(SERVICES, 700, "services.exe"),
        row(WSLSERVICE, SERVICES, "wslservice.exe"),
        row(POLL_PWSH, 5200, "pwsh.exe"),
        row(GIT, POLL_PWSH, "git.exe"),
        row(SSH, GIT, "ssh.exe"),
    ]
}

/// The service's creation time is absent on purpose: it runs as SYSTEM and
/// an unelevated server cannot read it.
fn git_over_ssh_times() -> Vec<(u32, u64)> {
    vec![(POLL_PWSH, 1_000), (GIT, 90_000), (SSH, 90_500)]
}

// ---------------------------------------------------------------------------
// bridge_launcher_in: who started this bridge, if that is established.
// ---------------------------------------------------------------------------

#[test]
fn the_ssh_that_git_started_has_git_as_its_launcher() {
    let t = git_over_ssh_table();
    assert_eq!(
        bridge_launcher_in(&t, SSH, GIT, &mut clock(&git_over_ssh_times())),
        Some(GIT),
        "git.exe is alive and older than the ssh.exe it started"
    );
}

#[test]
fn a_wsl_typed_in_another_shell_has_that_shell_as_its_launcher() {
    let t = vec![row(6100, 5200, "pwsh.exe"), row(7300, 6100, "wsl.exe")];
    assert_eq!(
        bridge_launcher_in(&t, 7300, 6100, &mut clock(&[(6100, 1_000), (7300, 50_000)])),
        Some(6100)
    );
}

#[test]
fn equal_creation_stamps_are_a_launcher() {
    // A parent and the child it starts at once routinely share a stamp
    // (`proc_tree::edge_is_genuine`).
    let t = vec![row(6100, 5200, "git.exe"), row(7300, 6100, "ssh.exe")];
    assert_eq!(
        bridge_launcher_in(&t, 7300, 6100, &mut clock(&[(6100, 50_000), (7300, 50_000)])),
        Some(6100)
    );
}

#[test]
fn a_bridge_under_wslservice_has_no_launcher() {
    // The shape the guard was written for.  It must stay counted whether or
    // not the service's creation time can be read.
    let t = vec![
        row(SERVICES, 700, "services.exe"),
        row(WSLSERVICE, SERVICES, "wslservice.exe"),
        row(7300, WSLSERVICE, "wsl.exe"),
        row(7400, WSLSERVICE, "wslhost.exe"),
    ];
    for bridge in [7300, 7400] {
        assert_eq!(
            bridge_launcher_in(&t, bridge, WSLSERVICE, &mut clock(&[(7300, 50_000), (7400, 50_100)])),
            None,
            "service time unreadable"
        );
        assert_eq!(
            bridge_launcher_in(
                &t,
                bridge,
                WSLSERVICE,
                &mut clock(&[(WSLSERVICE, 10), (7300, 50_000), (7400, 50_100)])
            ),
            None,
            "service time readable and older: still the service, still counted"
        );
    }
    // The name without its extension is the service too.
    let bare = vec![row(WSLSERVICE, SERVICES, "wslservice"), row(7300, WSLSERVICE, "wsl.exe")];
    assert_eq!(
        bridge_launcher_in(&bare, 7300, WSLSERVICE, &mut clock(&[(WSLSERVICE, 10), (7300, 50_000)])),
        None
    );
}

#[test]
fn a_bridge_whose_parent_has_exited_has_no_launcher() {
    // `cmd /c start /b wsl.exe`, or an MSYS fork stub that has exited: the
    // parent pid names nobody, so nothing says who started the bridge.
    let t = vec![row(6100, 5200, "pwsh.exe"), row(7300, 9999, "wsl.exe")];
    assert_eq!(
        bridge_launcher_in(&t, 7300, 9999, &mut clock(&[(6100, 1_000), (7300, 50_000)])),
        None
    );
}

#[test]
fn a_recycled_parent_pid_is_not_a_launcher() {
    // The bridge's real parent exited and its pid went to a process created
    // LATER than the bridge.  That process did not start it.
    let t = vec![row(6100, 5200, "notepad.exe"), row(7300, 6100, "ssh.exe")];
    assert_eq!(
        bridge_launcher_in(&t, 7300, 6100, &mut clock(&[(6100, 60_000), (7300, 50_000)])),
        None
    );
}

#[test]
fn an_unreadable_creation_time_is_not_a_launcher() {
    let t = vec![row(6100, 5200, "sshd.exe"), row(7300, 6100, "ssh.exe")];
    // The parent's time cannot be read (another user, a service).
    assert_eq!(bridge_launcher_in(&t, 7300, 6100, &mut clock(&[(7300, 50_000)])), None);
    // The bridge's own time cannot be read.
    assert_eq!(bridge_launcher_in(&t, 7300, 6100, &mut clock(&[(6100, 1_000)])), None);
}

#[test]
fn a_process_is_not_its_own_launcher() {
    let t = vec![row(7300, 7300, "wsl.exe")];
    assert_eq!(bridge_launcher_in(&t, 7300, 7300, &mut clock(&[(7300, 50_000)])), None);
}

#[test]
fn a_real_child_of_this_test_has_this_test_as_its_launcher() {
    // The rule on a live table: a process this test starts is alive, has
    // this test as its parent, and is younger than it.
    let mut child = match std::process::Command::new("cmd.exe")
        .args(["/c", "ping -n 6 127.0.0.1 >NUL"])
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return, // no cmd.exe: nothing to assert, do not fail the suite
    };
    let pid = child.id();
    let me = std::process::id();
    let table = process_table(Duration::ZERO).expect("process table");
    let found = table.iter().find(|(p, _, _)| *p == pid).map(|(_, ppid, _)| *ppid);
    if let Some(ppid) = found {
        assert_eq!(ppid, me, "the child names this test as its parent");
        assert_eq!(
            bridge_launcher_in(&table, pid, ppid, &mut |p| table.creation_of(p)),
            Some(me)
        );
    }
    let _ = child.kill();
    let _ = child.wait();
}

// ---------------------------------------------------------------------------
// boot_window_bridges_in: what the guard counts out of a whole table.
// ---------------------------------------------------------------------------

#[test]
fn a_fresh_ssh_under_git_does_not_arm_the_guard() {
    // The measured loss: ssh.exe 2986 ms old, started by git.exe.
    let t = git_over_ssh_table();
    let got = boot_window_bridges_in(
        &t,
        WINDOW,
        &mut ages(&[(SSH, 2_986), (GIT, 3_400), (POLL_PWSH, 900_000)]),
        &mut clock(&git_over_ssh_times()),
    );
    assert_eq!(got.unattributed, None, "nothing for the guard to count");
    assert_eq!(got.launched, Some((SSH, GIT, Duration::from_millis(2_986))));
}

#[test]
fn a_fresh_bridge_under_wslservice_arms_the_guard() {
    // The #579 shape, exactly as before: a bridge the service started 900 ms
    // ago must keep suppressing the broadcast.
    let mut t = git_over_ssh_table();
    t.push(row(7300, WSLSERVICE, "wsl.exe"));
    let got = boot_window_bridges_in(
        &t,
        WINDOW,
        &mut ages(&[(SSH, 2_986), (7300, 900)]),
        &mut clock(&[(POLL_PWSH, 1_000), (GIT, 90_000), (SSH, 90_500), (7300, 92_000)]),
    );
    assert_eq!(got.unattributed, Some((7300, Duration::from_millis(900))));
}

#[test]
fn the_service_helpers_of_a_cold_boot_arm_the_guard() {
    // What a cold boot leaves under the service (measured): wslrelay.exe and
    // wslhost.exe.  Their names start with wsl, so they count as before.
    for helper in ["wslrelay.exe", "wslhost.exe"] {
        let t = vec![
            row(SERVICES, 700, "services.exe"),
            row(WSLSERVICE, SERVICES, "wslservice.exe"),
            row(7300, WSLSERVICE, helper),
        ];
        let got = boot_window_bridges_in(&t, WINDOW, &mut ages(&[(7300, 1_800)]), &mut clock(&[(7300, 50_000)]));
        assert_eq!(got.unattributed, Some((7300, Duration::from_millis(1_800))), "{helper}");
    }
}

#[test]
fn a_fresh_orphan_bridge_arms_the_guard() {
    let t = vec![row(6100, 5200, "pwsh.exe"), row(7300, 9999, "wsl.exe")];
    let got = boot_window_bridges_in(
        &t,
        WINDOW,
        &mut ages(&[(7300, 700)]),
        &mut clock(&[(6100, 1_000), (7300, 50_000)]),
    );
    assert_eq!(got.unattributed, Some((7300, Duration::from_millis(700))));
    assert_eq!(got.launched, None);
}

#[test]
fn one_unattributed_bridge_is_enough_beside_any_number_of_launched_ones() {
    // The pane must stay guarded when both kinds are fresh at once, whatever
    // order the table lists them in.
    let launched_first = vec![
        row(GIT, POLL_PWSH, "git.exe"),
        row(SSH, GIT, "ssh.exe"),
        row(WSLSERVICE, SERVICES, "wslservice.exe"),
        row(7300, WSLSERVICE, "wsl.exe"),
    ];
    let mut service_first = launched_first.clone();
    service_first.reverse();
    for t in [launched_first, service_first] {
        let got = boot_window_bridges_in(
            &t,
            WINDOW,
            &mut ages(&[(SSH, 2_000), (7300, 900)]),
            &mut clock(&[(GIT, 90_000), (SSH, 90_500), (7300, 92_000)]),
        );
        assert_eq!(got.unattributed, Some((7300, Duration::from_millis(900))));
    }
}

#[test]
fn a_stale_bridge_is_neither_counted_nor_reported() {
    // The age bound still comes first: the stale `wsl.exe` of 30eab992
    // (measured 282625 s old) is not in the picture at all.
    let t = vec![
        row(WSLSERVICE, SERVICES, "wslservice.exe"),
        row(7300, WSLSERVICE, "wsl.exe"),
        row(GIT, POLL_PWSH, "git.exe"),
        row(SSH, GIT, "ssh.exe"),
    ];
    let got = boot_window_bridges_in(
        &t,
        WINDOW,
        &mut ages(&[(7300, 282_625_000), (SSH, 11_000)]),
        &mut clock(&[(GIT, 90_000), (SSH, 90_500), (7300, 10)]),
    );
    assert_eq!(got, BootWindowBridges::default());
}

#[test]
fn a_bridge_with_no_readable_age_is_neither_counted_nor_reported() {
    let t = vec![row(7300, 9999, "wsl.exe")];
    let got = boot_window_bridges_in(&t, WINDOW, &mut ages(&[]), &mut clock(&[]));
    assert_eq!(got, BootWindowBridges::default());
}

#[test]
fn the_service_itself_is_never_a_candidate() {
    // A restarted service is fresh, and its own parent (services.exe) is not
    // `wslservice`; it must not come back in as a bridge through either door.
    let t = vec![row(SERVICES, 700, "services.exe"), row(WSLSERVICE, SERVICES, "wslservice.exe")];
    let got = boot_window_bridges_in(
        &t,
        WINDOW,
        &mut ages(&[(WSLSERVICE, 100)]),
        &mut clock(&[(SERVICES, 10), (WSLSERVICE, 50_000)]),
    );
    assert_eq!(got, BootWindowBridges::default());
}

#[test]
fn only_processes_with_a_bridge_name_have_their_age_read() {
    // The scan runs on a key press, on the thread that writes keys to the
    // pane: it must not open every process on the machine.
    let t = git_over_ssh_table();
    let mut asked: Vec<u32> = Vec::new();
    let mut age_of = |pid: u32| {
        asked.push(pid);
        Some(Duration::from_millis(2_986))
    };
    let _ = boot_window_bridges_in(&t, WINDOW, &mut age_of, &mut clock(&git_over_ssh_times()));
    assert_eq!(asked, vec![SSH], "only ssh.exe is a bridge client in this table");
}

#[test]
fn recently_started_vt_bridge_is_the_counted_half_of_the_scan() {
    // On the live machine nothing fixed can be asserted (a real cold boot may
    // be in flight), but whatever the guard counts must be inside the window
    // it was asked for, and must not be a bridge with a launcher.
    if let Some((pid, age)) = recently_started_vt_bridge(WINDOW) {
        assert!(age <= WINDOW, "pid={pid} age={age:?} exceeds the window");
    }
    if let Some((bridge, launcher, _)) = boot_window_bridges(WINDOW).launched {
        assert_ne!(bridge, launcher);
    }
}
