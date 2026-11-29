// Ctrl+Shift+6 (Ctrl+^) reached a record reader with the right virtual key
// and Ctrl+Shift but character 0, where the keyboard writes 0x1E (measured
// with ToUnicodeEx on the US layout, and with tests/injector.cs "^^" at a bare
// console: vk 0x36 ch 0x1E LEFT_CTRL|SHIFT).  0x1E is also the byte tmux
// writes for C-^.  Every other Ctrl+digit, Ctrl+@ and Ctrl+Space keep 0.

use super::*;

fn record_char(c: char, shift: bool) -> Option<u16> {
    let seq = ctrl_key_win32_seq(c, shift)?;
    // ESC [ vk ; scan ; uchar ; down ; cs ; repeat _
    let body = seq.strip_prefix("\x1b[")?.strip_suffix('_')?;
    body.split(';').nth(2)?.parse().ok()
}

#[test]
fn ctrl_shift_6_carries_0x1e() {
    assert_eq!(ctrl_digit_record_char('6', true), 0x1E);
    assert_eq!(record_char('6', true), Some(0x1E));
    let vk = crate::platform::mouse_inject::char_to_vk('6');
    let scan = crate::platform::mouse_inject::vk_to_scan(vk);
    assert_eq!(
        ctrl_key_win32_seq('6', true).unwrap(),
        win32_input_key_seq(vk, scan, 0x1E, LEFT_CTRL_PRESSED | SHIFT_PRESSED)
    );
}

#[test]
fn every_other_ctrl_digit_and_ctrl_space_keep_0() {
    for c in "0123456789 ".chars() {
        for shift in [false, true] {
            if c == '6' && shift {
                continue;
            }
            assert_eq!(ctrl_digit_record_char(c, shift), 0, "C-{}{c:?}", if shift { "S-" } else { "" });
            assert_eq!(record_char(c, shift), Some(0), "C-{}{c:?}", if shift { "S-" } else { "" });
        }
    }
}

#[test]
fn the_windows_10_console_record_carries_it_too() {
    // #1095: the record written straight into the console on Windows 10.
    assert_eq!(legacy_host_key_record("C-S-6").map(|r| r.1), Some(0x1E));
    assert_eq!(legacy_host_key_record("C-6").map(|r| r.1), Some(0));
    assert_eq!(legacy_host_key_record("C-S-2").map(|r| r.1), Some(0));
}
