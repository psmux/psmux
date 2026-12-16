// r27-perf: a surge boots below normal when psmux commands create the panes,
// a spare claimed while booting is then raised at its prompt or a deadline,
// and idle spares hand their working set back. The policy functions of
// `crate::spare_boot`; the behaviour is measured by tests/test_pane_startup_perf.ps1,
// tests/test_creation_latency_gate.ps1 and tests/test_spare_boot_class_and_trim.ps1.
use super::*;

#[test]
fn a_knob_left_unset_takes_the_default() {
    assert_eq!(ms_knob(None, CLAIM_RAISE_DEFAULT), Some(CLAIM_RAISE_DEFAULT));
    assert_eq!(ms_knob(Some(""), CLAIM_RAISE_DEFAULT), Some(CLAIM_RAISE_DEFAULT));
    assert_eq!(ms_knob(Some("soon"), CLAIM_RAISE_DEFAULT), Some(CLAIM_RAISE_DEFAULT));
}

#[test]
fn a_knob_of_zero_turns_the_lever_off() {
    assert_eq!(ms_knob(Some("0"), CLAIM_RAISE_DEFAULT), None);
    assert_eq!(ms_knob(Some(" 0 "), CLAIM_RAISE_DEFAULT), None);
}

#[test]
fn a_knob_is_read_in_milliseconds() {
    assert_eq!(ms_knob(Some("250"), CLAIM_RAISE_DEFAULT), Some(Duration::from_millis(250)));
    assert_eq!(ms_knob(Some(" 1500\n"), CLAIM_RAISE_DEFAULT), Some(Duration::from_millis(1500)));
}

#[test]
fn a_claimed_booting_spare_waits_for_its_prompt() {
    let now = Instant::now();
    let deadline = now + CLAIM_RAISE_DEFAULT;
    // Blank screen, deadline ahead: it keeps the class of its batch.
    assert!(!raise_due(false, now, deadline));
    // Its prompt is on screen: it is the user's pane.
    assert!(raise_due(true, now, deadline));
}

#[test]
fn a_claimed_booting_spare_is_raised_at_the_deadline_whatever_it_shows() {
    let now = Instant::now();
    assert!(raise_due(false, now, now));
    assert!(raise_due(false, now + Duration::from_millis(1), now));
}

#[test]
fn the_wait_for_a_prompt_is_no_longer_than_the_ready_backstop() {
    // A shell that draws nothing must not stay below normal longer than the
    // pool would have waited before calling it ready.
    assert!(CLAIM_RAISE_DEFAULT <= crate::types::WARM_READY_MAX_WAIT);
}

#[test]
fn the_surge_class_knob_has_three_states() {
    // Unset, empty or unknown: the normal class surge, as before.
    assert_eq!(surge_class(None), Some(false));
    assert_eq!(surge_class(Some("")), Some(false));
    assert_eq!(surge_class(Some("fast")), Some(false));
    assert_eq!(surge_class(Some(" Normal ")), Some(false));
    // Opt in: below normal for everyone, or by who creates the panes.
    assert_eq!(surge_class(Some("below")), Some(true));
    assert_eq!(surge_class(Some("AUTO")), None);
}

#[test]
fn only_the_psmux_command_counts_as_command_driven() {
    for n in ["psmux", "psmux.exe", "PSMUX.EXE", "tmux.exe", "pmux"] {
        assert!(is_cli_image(n), "{n}");
    }
    // The gate's raw socket harness, an editor plugin, a shell.
    for n in ["pwsh", "pwsh.exe", "powershell.exe", "python.exe", "psmux-helper.exe", ""] {
        assert!(!is_cli_image(n), "{n}");
    }
}

#[test]
fn nothing_is_command_driven_until_a_command_creates_a_pane() {
    // No one shot creation has been noted in this process.
    assert!(!cli_driven());
}

#[test]
fn the_tick_raises_nothing_and_trims_nothing_while_nothing_is_pending() {
    // One atomic load on the server loop: no lock, no process handle.
    tick(Instant::now());
}

#[test]
fn trimming_a_process_that_is_gone_fails_open() {
    // pid 0 is the idle process: OpenProcess refuses it.
    assert!(!trim_now(0));
}


#[test]
fn the_first_claimed_booting_spare_is_raised_at_its_claim() {
    // Nobody else is booting towards a prompt: this is the pane being waited on.
    assert!(raise_first(0));
    // One already is: the next keeps the class of its batch until its prompt.
    assert!(!raise_first(1));
    assert!(!raise_first(3));
}

#[test]
fn the_trim_is_opt_in() {
    // Unset, empty, unreadable or zero: nothing is trimmed, as before.
    assert_eq!(ms_opt_in(None), None);
    assert_eq!(ms_opt_in(Some("")), None);
    assert_eq!(ms_opt_in(Some("on")), None);
    assert_eq!(ms_opt_in(Some("0")), None);
    // A delay turns it on.
    assert_eq!(ms_opt_in(Some(" 2000 ")), Some(TRIM_AFTER_SUGGESTED));
    assert_eq!(ms_opt_in(Some("500")), Some(Duration::from_millis(500)));
}
