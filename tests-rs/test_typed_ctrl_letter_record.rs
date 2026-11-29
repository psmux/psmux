// A typed Ctrl+<letter> (the attached client's `send-key C-x`) reached a
// record reading pane as another key for C-h, C-i, C-j and C-m: the C- arm
// wrote the bare control byte, and conhost's VT input parser (Windows 11
// 26200, conhost 10.0.26100.5074) made Ctrl+Backspace, Tab, Ctrl+Enter and
// Enter of 08, 09, 0A and 0D.  PSReadLine ran Ctrl+Enter for a Ctrl+J it had
// a handler for.  `send-keys C-x` from the command line wrote the win32 input
// record instead (#305), which arrives as the Ctrl+letter for every letter.
// The typed route now writes that same record on a host that parses win32
// input mode; C-c keeps its byte, and every other host keeps tmux's bytes.

use super::*;
use crate::input::pane_input_fixture::{fixture, pane};

struct HostBuild;
impl HostBuild {
    fn set(build: Option<u32>) -> HostBuild {
        TEST_WIN32_INPUT_HOST_BUILD.with(|b| b.set(build));
        HostBuild
    }
}
impl Drop for HostBuild {
    fn drop(&mut self) {
        TEST_WIN32_INPUT_HOST_BUILD.with(|b| b.set(None));
    }
}

fn letters() -> impl Iterator<Item = char> {
    ('a'..='z').filter(|&c| c != 'c')
}

#[test]
fn the_record_is_the_letters_virtual_key_control_character_and_left_ctrl() {
    for c in letters() {
        let vk = crate::platform::mouse_inject::char_to_vk(c);
        let scan = crate::platform::mouse_inject::vk_to_scan(vk);
        let want = win32_input_key_seq(vk, scan, (c as u16) & 0x1F, LEFT_CTRL_PRESSED);
        assert_eq!(ctrl_letter_win32_seq(c).as_deref(), Some(want.as_str()), "C-{c}");
        assert_eq!(vk, c.to_ascii_uppercase() as u16, "C-{c} virtual key");
    }
    assert_eq!(ctrl_letter_win32_seq('c'), None, "C-c keeps the interrupt path");
    assert_eq!(ctrl_letter_win32_seq('C'), None);
    for c in ['1', ' ', '[', '/', '@'] {
        assert_eq!(ctrl_letter_win32_seq(c), None, "C-{c} is not a letter");
    }
}

#[test]
fn a_typed_ctrl_letter_is_the_record_on_a_host_that_parses_win32_input() {
    let _b = HostBuild::set(Some(26200));
    let (mut app, rec) = fixture(true);
    for c in letters() {
        send_key_to_active(&mut app, &format!("C-{c}")).unwrap();
        assert_eq!(rec.take(), ctrl_letter_win32_seq(c).unwrap().into_bytes(), "C-{c}");
    }
    assert!(pane(&mut app).win32_input_latched, "the record latches the ConPTY (#588)");
}

#[test]
fn c_c_keeps_its_byte() {
    let _b = HostBuild::set(Some(26200));
    let (mut app, rec) = fixture(true);
    send_key_to_active(&mut app, "C-c").unwrap();
    assert_eq!(rec.take(), vec![0x03]);
    assert!(!pane(&mut app).win32_input_latched);
}

#[test]
fn a_host_without_win32_input_keeps_tmuxs_control_bytes() {
    // No request from the host (OpenConsole 1.0.2005, #845), and the Windows
    // 10 inbox host whatever the stream says (#1097): tmux's standard bytes.
    for (build, asked) in [(Some(26200), false), (Some(19045), true), (Some(19045), false)] {
        let _b = HostBuild::set(build);
        let (mut app, rec) = fixture(asked);
        for c in letters() {
            send_key_to_active(&mut app, &format!("C-{c}")).unwrap();
            assert_eq!(rec.take(), vec![(c as u8) & 0x1F], "C-{c} build={build:?} asked={asked}");
        }
        assert!(!pane(&mut app).win32_input_latched, "build={build:?} asked={asked}");
    }
}

#[test]
fn an_extended_key_mode_keeps_tmuxs_extended_form() {
    // #860 runs ahead of the legacy arms: mode 2 gets CSI 27;5;k~, mode 1
    // keeps the standard bytes for letters (input_key_mode1), and so the
    // record never replaces either.
    let _b = HostBuild::set(Some(26200));
    let (mut app, rec) = fixture(true);
    pane(&mut app).term.lock().unwrap().screen_mut().set_extended_keys_mode(2);
    for c in ['h', 'i', 'j', 'm'] {
        send_key_to_active(&mut app, &format!("C-{c}")).unwrap();
        let (code, mods) = crate::config::parse_key_string(&format!("C-{c}")).unwrap();
        let want = crate::extended_keys::encode_name(2, true, code, mods).unwrap();
        assert_eq!(rec.take(), want, "C-{c} in mode 2");
    }
}
