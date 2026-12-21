// The pane's last prompt and command from OSC 133, as tmux 3.8 keeps them on
// the window_pane and sets them in `input_osc_133` (input.c:3266-3337), and
// the events for the hooks. Each expectation was measured from tmux 3.8 in
// WSL with `#{pane_command_*}` and `#{pane_last_prompt_time}`.

use vt100_psmux as vt100;
use vt100::{ShellCommand, ShellEvent};

fn parser() -> vt100::Parser {
    vt100::Parser::new(10, 40, 100)
}

fn osc(kind: &str) -> String {
    format!("\x1b]133;{}\x07", kind)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn near_now(t: Option<i64>) -> bool {
    let n = now();
    t.is_some_and(|t| (n - 2..=n).contains(&t))
}

#[test]
fn a_fresh_pane_has_nothing() {
    let p = parser();
    assert_eq!(p.screen().shell_state(), ShellCommand::default());
    assert_eq!(p.screen().shell_state().duration(now()), None);
}

#[test]
fn a_and_n_set_the_prompt_time() {
    for kind in ["A", "N", "Aid=1"] {
        let mut p = parser();
        p.process(osc(kind).as_bytes());
        let s = p.screen().shell_state();
        assert!(near_now(s.last_prompt_time), "{kind}");
        assert_eq!(s.start_time, None, "{kind}");
        assert!(!s.running, "{kind}");
        assert_eq!(p.screen_mut().take_shell_events(), vec![ShellEvent::Prompt], "{kind}");
    }
}

#[test]
fn p_b_and_i_change_nothing() {
    let mut p = parser();
    p.process(format!("{}{}{}{}", osc("P"), osc("P;k=s"), osc("B"), osc("I")).as_bytes());
    assert_eq!(p.screen().shell_state(), ShellCommand::default());
    assert!(p.screen_mut().take_shell_events().is_empty());
}

#[test]
fn c_starts_a_command_and_d_ends_it() {
    let mut p = parser();
    p.process(osc("D;5").as_bytes());
    p.process(osc("C").as_bytes());
    let s = p.screen().shell_state();
    assert!(s.running);
    assert!(near_now(s.start_time));
    assert_eq!(s.end_time, None, "C clears the end of the last command");
    assert_eq!(s.status, None, "C clears the last status");
    p.process(osc("D;3").as_bytes());
    let s = p.screen().shell_state();
    assert!(!s.running);
    assert!(near_now(s.end_time));
    assert_eq!(s.status, Some(3));
    assert_eq!(
        p.screen_mut().take_shell_events(),
        vec![ShellEvent::CommandFinished, ShellEvent::CommandStarted, ShellEvent::CommandFinished]
    );
    assert!(p.screen_mut().take_shell_events().is_empty(), "taken");
}

#[test]
fn n_during_a_command_keeps_it_running() {
    // Measured: after C then N, #{pane_command_running} stayed 1.
    let mut p = parser();
    p.process(format!("{}{}", osc("C"), osc("N")).as_bytes());
    assert!(p.screen().shell_state().running);
}

#[test]
fn d_reads_the_exit_status_as_tmux() {
    // Measured, each after `D...`: #{pane_command_status}.
    for (kind, want) in [
        ("D", 0),
        ("D;", 0),
        ("D;abc", 255),
        ("D;300", 255),
        ("D;7;aid=1", 7),
        ("D;aid=1", 0),
        ("D;;5", 0),
        ("D; 9", 9),
        ("D;+4", 4),
        ("Dx;5", 0),
        ("D;-1", 255),
        ("D;255", 255),
        ("D;0", 0),
    ] {
        let mut p = parser();
        p.process(osc(kind).as_bytes());
        assert_eq!(p.screen().shell_state().status, Some(want), "{kind}");
    }
}

#[test]
fn ris_keeps_the_command() {
    // Measured: C, then RIS: running 1 and the start time stay.
    let mut p = parser();
    p.process(format!("{}{}", osc("A"), osc("C")).as_bytes());
    let before = p.screen().shell_state();
    p.process(b"\x1bc");
    assert_eq!(p.screen().shell_state(), before);
    assert_eq!(p.screen_mut().take_shell_events(), vec![ShellEvent::Prompt, ShellEvent::CommandStarted]);
}

#[test]
fn a_respawn_keeps_the_command() {
    // tmux keeps it on the window_pane, which respawn-pane reuses (only
    // window_pane_create sets it, window.c:1446).
    let mut p = parser();
    p.process(format!("{}{}", osc("C"), osc("D;4")).as_bytes());
    let before = p.screen().shell_state();
    p.screen_mut().reinit_keep_history();
    assert_eq!(p.screen().shell_state(), before);
}

#[test]
fn osc_633_is_not_osc_133() {
    // Measured: tmux reads OSC 133 only.
    let mut p = parser();
    p.process(b"\x1b]633;A\x07\x1b]633;C\x07\x1b]633;D;1\x07");
    assert_eq!(p.screen().shell_state(), ShellCommand::default());
    assert!(p.screen_mut().take_shell_events().is_empty());
}

#[test]
fn the_alternate_screen_shares_it() {
    let mut p = parser();
    p.process(b"\x1b[?1049h");
    p.process(osc("C").as_bytes());
    p.process(b"\x1b[?1049l");
    assert!(p.screen().shell_state().running);
}

#[test]
fn events_are_bounded() {
    let mut p = parser();
    p.process(osc("A").repeat(vt100::MAX_SHELL_EVENTS + 5).as_bytes());
    assert_eq!(p.screen_mut().take_shell_events().len(), vt100::MAX_SHELL_EVENTS);
}

#[test]
fn the_duration_counts_as_tmux() {
    // format_cb_pane_command_duration (format.c:2400-2415): to now while it
    // runs, else to its end, never below 0, nothing before the first C.
    let running = ShellCommand { start_time: Some(100), running: true, ..Default::default() };
    assert_eq!(running.duration(107), Some(7));
    assert_eq!(running.duration(90), Some(0));
    let ended = ShellCommand { start_time: Some(100), end_time: Some(103), ..Default::default() };
    assert_eq!(ended.duration(200), Some(3));
    let ended_before = ShellCommand { start_time: Some(100), end_time: Some(99), ..Default::default() };
    assert_eq!(ended_before.duration(200), Some(0));
    let no_start = ShellCommand { end_time: Some(99), status: Some(0), ..Default::default() };
    assert_eq!(no_start.duration(200), None);
}

#[test]
fn hooks_are_named_as_tmux() {
    assert_eq!(ShellEvent::Prompt.hook(), "pane-shell-prompt");
    assert_eq!(ShellEvent::CommandStarted.hook(), "pane-command-started");
    assert_eq!(ShellEvent::CommandFinished.hook(), "pane-command-finished");
}
