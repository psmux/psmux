//! Console input records crossterm 0.29 loses or misreads, taken before
//! crossterm reads them (issue #742).
//!
//! On the console input route (Windows Terminal, conhost, every host where
//! `needs_vt_input()` is false) the client reads its input through crossterm,
//! which calls `ReadConsoleInputW` and parses each `KEY_EVENT` record. Four kinds
//! of record do not come out of that parser as the client needs them. The first
//! two never come out at all:
//!
//! 1. Characters outside the Basic Multilingual Plane. The console hands one
//!    over as a key down AND a key up record per UTF-16 code unit, all with
//!    `vk = 0`. For U+1F60A that is `down D83D, up D83D, down DE0A, up DE0A`,
//!    whether it was pasted, committed by an IME or picked from the Win+.
//!    emoji panel. crossterm's `handle_surrogate` pairs consecutive surrogate
//!    values without looking at `bKeyDown`, so it pairs (high, high) and then
//!    (low, low), both fail to decode, and all four halves vanish. Upstream
//!    issues #787 #848 #1008 #1072, PRs #857 #1009 #1073, none merged, and
//!    0.29.0 is still the newest release.
//! 2. Control characters delivered as `vk = 0` with the character in
//!    `uChar`. crossterm sends those to `ToUnicodeEx(vk = 0)`, which has no
//!    character for them, so the key was dropped. This half is defensive: no
//!    terminal measured types a control key in this shape. A ConPTY host that
//!    writes bytes (mintty through the Cygwin pseudo console, winpty, sshd)
//!    gets a real virtual key from conhost (`VkKeyScanW` maps every C0 byte
//!    in every layout tried: 0x02 is Ctrl+B, 0x0A is Ctrl+Enter), and so does
//!    a conhost paste. What does produce it: WM_CHAR posted to a console
//!    window with no key behind it, a win32-input-mode report with Vk=0, and
//!    WriteConsoleInput. Those were dropped before and arrive now; nothing
//!    that carried a virtual key passes through here. A SendInput
//!    KEYEVENTF_UNICODE control character arrives as vk = VK_PACKET (0xE7),
//!    which is not this shape and is still crossterm's.
//! 3. An Alt code character (issue #766): Alt up carrying the character in
//!    `uChar`. crossterm reports a Release, which the client does not forward,
//!    so the character vanished. It is decoded here as a key press.
//! 4. Not lost, but misread (a normalization, not a repair of a loss): a key
//!    record with the AltGr signature (LEFT_CTRL and RIGHT_ALT held, LEFT_ALT
//!    not held) and a lowercase ASCII letter in `uChar`. The console reports
//!    AltGr that way (Turkish Q `i`, and every `i` of a paste on that layout).
//!    crossterm hands it on as Char with CONTROL | ALT, which the client reads
//!    as a Ctrl+Alt chord. It is decoded here as the plain letter, with no
//!    modifiers. This is a policy on the console route: such a record is
//!    treated as text, and any other Ctrl+Alt shape stays a chord.
//!
//! The seam: the client reads every queued console record in one batch and
//! decodes it itself (`console_reader.rs`, issue #766). Each record goes
//! through [`ConsoleTap::classify`] first, in order. When it is one of the
//! records above, the tap decodes it the way psmux's own VT route reader does
//! (`ssh_input.rs`: key up records are skipped before pairing, and control
//! bytes map to the same keys; the AltGr letter of item 4 becomes the plain
//! letter). Every other record (ordinary keys, modifiers, mouse, resize,
//! focus, the win32 input mode keys, Ctrl+Alt records without the AltGr
//! signature or without a lowercase ASCII letter in `uChar`) goes to
//! `console_reader`'s port of crossterm's own parser, as it went to crossterm
//! before. (Before #766 the tap peeked the head record before each one record
//! crossterm read; the verdicts are the same.)
//!
//! The decision logic is [`ConsoleTap::classify`], pure and unit tested.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

/// The fields of a `KEY_EVENT_RECORD` the tap decides on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KeyRec {
    pub key_down: bool,
    pub vk: u16,
    pub u_char: u16,
    pub ctrl_state: u32,
}

/// What to do with the record at the head of the console input buffer.
#[derive(Debug, PartialEq)]
pub(crate) enum Verdict {
    /// Leave it for crossterm.
    NotOurs,
    /// Consume it; it completes this event, or nothing yet.
    Consumed(Option<Event>),
}

const VK_MENU: u16 = 0x12;
const ESC: u16 = 0x1B;

// dwControlKeyState bits.
const RIGHT_ALT_PRESSED: u32 = 0x0001;
const LEFT_ALT_PRESSED: u32 = 0x0002;
const RIGHT_CTRL_PRESSED: u32 = 0x0004;
const LEFT_CTRL_PRESSED: u32 = 0x0008;
const SHIFT_PRESSED: u32 = 0x0010;

/// Surrogate pairing state carried between records and between reads, so a
/// pair split across two `ReadConsoleInputW` batches still decodes.
#[derive(Default, Debug)]
pub(crate) struct ConsoleTap {
    high: Option<u16>,
}

fn press(code: KeyCode, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        state: KeyEventState::empty(),
    })
}

/// The same modifier mapping crossterm applies to a character record, so a
/// non BMP character carries what a BMP one in the same position would.
fn modifiers(ctrl_state: u32) -> KeyModifiers {
    let mut m = KeyModifiers::empty();
    if ctrl_state & SHIFT_PRESSED != 0 { m |= KeyModifiers::SHIFT; }
    if ctrl_state & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0 { m |= KeyModifiers::CONTROL; }
    if ctrl_state & (LEFT_ALT_PRESSED | RIGHT_ALT_PRESSED) != 0 { m |= KeyModifiers::ALT; }
    m
}

/// A control character as the key it stands for, matching the VT route's
/// ground state (`ssh_input.rs`): CR is Enter, HT is Tab, 0x01 to 0x1A are
/// C-a to C-z (so 0x08 is C-h and 0x0A is C-j, as tmux reads them), and 0x1C
/// to 0x1F are C-\ C-] C-^ C-_. NUL never gets here: a vk = 0 record with no
/// character carries nothing to decode.
fn control_key(u: u16) -> Option<Event> {
    Some(match u {
        0x0D => press(KeyCode::Enter, KeyModifiers::empty()),
        0x09 => press(KeyCode::Tab, KeyModifiers::empty()),
        0x01..=0x1A => press(KeyCode::Char((b'a' + (u as u8) - 1) as char), KeyModifiers::CONTROL),
        0x1C => press(KeyCode::Char('\\'), KeyModifiers::CONTROL),
        0x1D => press(KeyCode::Char(']'), KeyModifiers::CONTROL),
        0x1E => press(KeyCode::Char('^'), KeyModifiers::CONTROL),
        0x1F => press(KeyCode::Char('_'), KeyModifiers::CONTROL),
        _ => return None,
    })
}

/// The Alt UP record that completes an Alt code and carries its character
/// (a BMP character above the C0 range; surrogate halves and control
/// characters have their own branches). Shared with the VT route's reader,
/// which skips every other key up record.
pub(crate) fn alt_code_release_char(key_down: bool, vk: u16, u_char: u16) -> bool {
    !key_down && vk == VK_MENU && u_char > 0x1F && !(0xD800..=0xDFFF).contains(&u_char)
}

/// The AltGr signature (LEFT_CTRL and RIGHT_ALT held, LEFT_ALT not held) with
/// a lowercase ASCII letter in uChar: AltGr text (see the branch in
/// [`ConsoleTap::classify`]). Shift and the lock bits are not looked at.
fn altgr_ascii_letter(rec: &KeyRec) -> bool {
    rec.ctrl_state & LEFT_CTRL_PRESSED != 0
        && rec.ctrl_state & RIGHT_ALT_PRESSED != 0
        && rec.ctrl_state & LEFT_ALT_PRESSED == 0
        && (b'a' as u16..=b'z' as u16).contains(&rec.u_char)
}

impl ConsoleTap {
    pub fn new() -> Self { Self::default() }

    /// Decide on the record at the head of the buffer. `None` is a record that
    /// is not a `KEY_EVENT` (mouse, resize, focus, menu): never ours, and it
    /// leaves a pending high surrogate alone.
    pub fn classify(&mut self, rec: Option<KeyRec>) -> Verdict {
        let rec = match rec {
            Some(r) => r,
            None => return Verdict::NotOurs,
        };
        let u = rec.u_char;

        if (0xD800..=0xDFFF).contains(&u) {
            // A key up half is the console's echo of the key down half; the
            // pairing must never see it. The one release that carries a real
            // character is crossterm's Alt code exception (Alt key up with a
            // uChar), honoured here the same way.
            let counts = rec.key_down || rec.vk == VK_MENU;
            if !counts {
                return Verdict::Consumed(None);
            }
            if u <= 0xDBFF {
                // A high half. A second high replaces a first that never got
                // its low, the way decode_utf16_unit does on the VT route.
                self.high = Some(u);
                return Verdict::Consumed(None);
            }
            // A low half: it completes the pending high, or it is an orphan.
            return Verdict::Consumed(self.high.take().and_then(|hi| {
                let cp = 0x10000 + ((hi as u32 - 0xD800) << 10) + (u as u32 - 0xDC00);
                char::from_u32(cp).map(|ch| press(KeyCode::Char(ch), modifiers(rec.ctrl_state)))
            }));
        }

        // A control character with no virtual key.
        //
        // ESC included (issue #860): a Windows Terminal `sendInput` action
        // delivers every character it writes in this shape, so a key mapped
        // to "\u001b" (the usual way to make Ctrl+[ an Escape) reached
        // crossterm as a record it drops, and the key never arrived. It goes
        // out as the Escape key now, and an extended key typed the same way
        // (`ESC [ 32 ; 5 u`) still decodes: the Escape is handed to
        // EscCoalesce, which sees the `[` already queued behind it, holds it,
        // and lets recover_csi_u take the whole sequence with it.
        if rec.vk == 0 && u != 0 && u <= 0x1F {
            if !rec.key_down {
                return Verdict::Consumed(None);
            }
            self.high = None;
            if u == ESC {
                return Verdict::Consumed(Some(press(KeyCode::Esc, KeyModifiers::empty())));
            }
            return Verdict::Consumed(control_key(u));
        }

        // An Alt code character (issue #766). The console delivers a
        // character no key on the layout produces (an em dash written into a
        // pseudoconsole by node-pty, or Alt+0151 typed by hand) as Alt down,
        // numpad digits, then Alt UP carrying the character. crossterm reports
        // that as a Release, and the client forwards only Press and Repeat,
        // so the character vanished: `—` never reached the pane. It is decoded
        // here as the key press it stands for.
        if alt_code_release_char(rec.key_down, rec.vk, u) {
            self.high = None;
            return Verdict::Consumed(
                char::from_u32(u as u32).map(|ch| press(KeyCode::Char(ch), modifiers(rec.ctrl_state))),
            );
        }

        // A lowercase ASCII letter the layout typed with AltGr. Windows reports
        // AltGr as Ctrl+Alt, and the client tells AltGr text from a Ctrl+Alt
        // chord by the character (`is_altgr_char`): anything but a lowercase
        // ASCII letter is AltGr. Turkish Q also types `i` as AltGr+I, and a
        // pasted `i` arrives exactly that way (the console host picks the key
        // with VkKeyScanW), so every `i` of a paste went to the pane as C-M-i,
        // a Tab, and broke the paste in two. The policy: a record with the
        // AltGr signature (LEFT_CTRL | RIGHT_ALT, no LEFT_ALT, as the paste
        // records carry) and a lowercase ASCII letter in uChar is text. Every
        // other Ctrl+Alt shape, left Ctrl + left Alt above all, stays a chord.
        if altgr_ascii_letter(&rec) {
            // The key up goes on as the plain letter's release, not dropped:
            // the paste head rule (PasteHeadEvidence::head_released) reads a
            // host written pair by its release, so a paste opening on `i`
            // would otherwise go out as typing.
            let kind = if rec.key_down { KeyEventKind::Press } else { KeyEventKind::Release };
            if rec.key_down {
                self.high = None;
            }
            return Verdict::Consumed(Some(Event::Key(KeyEvent {
                code: KeyCode::Char(u as u8 as char),
                modifiers: KeyModifiers::empty(),
                kind,
                state: KeyEventState::empty(),
            })));
        }

        // Anything else is crossterm's. A character key arriving between two
        // halves breaks the pair, which is what crossterm itself does with its
        // buffer when any other key event comes first.
        if rec.key_down && u != 0 {
            self.high = None;
        }
        Verdict::NotOurs
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_issue742_console_tap.rs"]
mod tests_issue742_console_tap;

#[cfg(test)]
#[path = "../tests-rs/test_issue766_alt_code_char.rs"]
mod tests_issue766_alt_code_char;

#[cfg(test)]
#[path = "../tests-rs/test_altgr_letter_console_tap.rs"]
mod tests_altgr_letter_console_tap;
