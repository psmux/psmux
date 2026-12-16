// Speculative shells (pool spares, panes of an unclaimed standby) boot below
// normal; a shell somebody uses runs at the class a cold spawned pane has.

use super::*;

#[test]
fn spares_and_standby_panes_are_speculative() {
    assert!(shell_is_speculative(true, false));
    assert!(shell_is_speculative(true, true));
    assert!(shell_is_speculative(false, true));
}

#[test]
fn a_pane_of_a_real_session_is_not_speculative() {
    assert!(!shell_is_speculative(false, false));
}

#[test]
fn a_spare_is_speculative_whether_or_not_the_pool_surges() {
    // A lone creation's refill may wait seconds for its claim.
    assert!(spare_class_is_speculative(false, true));
    // A surge spare boots below normal too (r27-perf): at normal class a
    // surge took every processor from the command the user had just run.
    assert!(spare_class_is_speculative(true, true));
}

#[test]
fn the_old_surge_class_boots_surge_spares_at_the_pane_class() {
    // PSMUX_WARM_SURGE_CLASS=normal
    assert!(spare_class_is_speculative(false, false));
    assert!(!spare_class_is_speculative(true, false));
}

#[test]
fn speculative_shells_run_below_normal() {
    assert_eq!(shell_priority_class(true), 0x0000_4000);
}

#[test]
fn used_shells_run_at_the_cold_spawn_class() {
    // NORMAL_PRIORITY_CLASS: what CreateProcessW gives a child of an
    // above normal or high parent when no class flag is passed.
    assert_eq!(shell_priority_class(false), 0x0000_0020);
}

#[test]
fn psmux_never_offers_below_normal_for_itself() {
    // shell_priority_class(false) restores NORMAL on the premise that psmux
    // never runs below normal, so no child of the server inherits it.
    assert_eq!(normalize_priority("below-normal"), None);
    assert_eq!(normalize_priority("idle"), None);
}

#[cfg(windows)]
#[test]
fn set_shell_priority_round_trips_on_a_real_process() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = std::process::Command::new("cmd.exe")
        .args(["/c", "ping -n 30 127.0.0.1 >nul"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn cmd");
    let pid = child.id();
    let class_of = |pid: u32| -> u32 {
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> isize;
            fn GetPriorityClass(handle: *mut std::ffi::c_void) -> u32;
            fn CloseHandle(handle: isize) -> i32;
        }
        unsafe {
            let h = OpenProcess(0x1000, 0, pid);
            assert_ne!(h, 0);
            let c = GetPriorityClass(h as *mut std::ffi::c_void);
            CloseHandle(h);
            c
        }
    };
    assert!(set_shell_priority(pid, true));
    assert_eq!(class_of(pid), shell_priority_class(true));
    assert!(set_shell_priority(pid, false));
    assert_eq!(class_of(pid), shell_priority_class(false));
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn only_descendants_still_at_the_speculative_class_are_raised() {
    // Inherited from the booting shell: raised with it.
    assert!(descendant_needs_raise(Some(shell_priority_class(true))));
    // Already at the pane class, or a class something chose: left alone.
    assert!(!descendant_needs_raise(Some(shell_priority_class(false))));
    assert!(!descendant_needs_raise(Some(0x0000_0040))); // IDLE
    assert!(!descendant_needs_raise(Some(0x0000_8000))); // ABOVE_NORMAL
    // Gone or unreadable.
    assert!(!descendant_needs_raise(None));
}

#[test]
fn set_shell_priority_fails_open_for_a_missing_pid() {
    // PID 0 is the idle process, which a user process cannot open for
    // PROCESS_SET_INFORMATION; the call reports false and changes nothing.
    assert!(!set_shell_priority(0, true));
}
