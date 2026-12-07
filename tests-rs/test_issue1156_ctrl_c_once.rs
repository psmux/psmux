// Issue #1156: one Ctrl+C must reach the pane as ONE interrupt.
//
// Every Ctrl+C path (send-keys C-c, a key typed into an attached client)
// writes the raw 0x03 byte to the pane and asks `send_ctrl_c_event` whether a
// console broadcast is needed on top.  On a cooked console (PROCESSED_INPUT
// on: python, node, .NET, ping, cmd at a prompt) conhost already turns that
// byte into a CTRL_C_EVENT, so a broadcast there is a second SIGINT.  tmux
// writes one byte and the line discipline raises one SIGINT; the plan below
// keeps that count at one on Windows too.

use super::*;

const PROCESSED: u32 = 0x0001;
// Modes measured on real panes.
const COOKED_DEFAULT: u32 = 0x01F7; // python / node / cmd running a program
const PSREADLINE_RAW: u32 = 0x0206; // pwsh idle at a PSReadLine prompt
const TUI_RAW: u32 = 0x0208; // nvim, Copilot CLI

#[test]
fn cooked_console_gets_no_broadcast_the_byte_signals() {
    for &shell in &[true, false] {
        assert_eq!(ctrl_c_broadcast_plan(COOKED_DEFAULT, shell), CtrlCPlan::ByteSignals,
            "PROCESSED_INPUT on (fg_is_shell={}): a broadcast would be the second SIGINT", shell);
        assert_eq!(ctrl_c_broadcast_plan(PROCESSED, shell), CtrlCPlan::ByteSignals);
    }
}

#[test]
fn raw_shell_prompt_still_gets_the_broadcast() {
    assert_eq!(ctrl_c_broadcast_plan(PSREADLINE_RAW, true), CtrlCPlan::BroadcastRawShell);
}

#[test]
fn raw_tui_gets_only_the_byte() {
    assert_eq!(ctrl_c_broadcast_plan(TUI_RAW, false), CtrlCPlan::ByteOnly);
    assert_eq!(ctrl_c_broadcast_plan(0, false), CtrlCPlan::ByteOnly);
}

#[test]
fn every_mode_yields_at_most_one_signal_source() {
    // Exactly one of {conhost conversion, psmux broadcast} may raise the
    // CTRL_C_EVENT for a press, never both.
    for mode in 0u32..0x400 {
        for &shell in &[true, false] {
            let conhost_converts = mode & PROCESSED != 0;
            let broadcast = ctrl_c_broadcast_plan(mode, shell) == CtrlCPlan::BroadcastRawShell;
            assert!(!(conhost_converts && broadcast), "mode 0x{:04X} shell={} would signal twice", mode, shell);
        }
    }
}
