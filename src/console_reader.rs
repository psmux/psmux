//! The client's console input, read in batches (issue #766).
//!
//! crossterm 0.29 reads the console one record per call: every
//! `poll(Duration::ZERO)` + `read()` is a `WaitForMultipleObjects`, a
//! `GetNumberOfConsoleInputEvents` and a one record `ReadConsoleInputW`, and
//! the #742 tap (`console_tap.rs`) peeked the head record before each one. On
//! a host where those calls are slow (a Hyper-V Windows 11 guest: about 0.3 ms
//! a record), a 424 character paste, 850 records, took 255 to 330 ms to drain,
//! with no psmux at all (`tests/records766.cs single`). A CR written 200 ms
//! after the paste was then queued behind it and read right after its last
//! character, and the stage 2 paste rule took it as part of the paste:
//! `ESC[200~ text CR ESC[201~`. One `ReadConsoleInputW` for everything queued
//! drained the same paste in 3 ms and read the CR 200 ms later.
//!
//! So the client now takes every queued record in one read and turns them
//! into events itself, one at a time as it asks for them:
//! - the #742 tap's verdict first, per record, as before ([`ConsoleTap`]);
//! - everything else exactly as crossterm 0.29 parses it
//!   (`crossterm/src/event/sys/windows/parse.rs` and its `source/windows.rs`,
//!   MIT licensed, Copyright (c) 2019 Timon), ported below with the same
//!   decisions, including its quirks.
//!
//! The client never reads the console through crossterm and through this at
//! the same time: every read on the console route goes through
//! [`next_event`]. Waits check [`has_queued`] first, since a console handle is
//! signalled only while records are still in the console's own buffer.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::console_tap::{ConsoleTap, KeyRec, Verdict};

/// An `INPUT_RECORD`: the event type and the 16 byte union.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RawRecord {
    pub event_type: u16,
    pub _pad: u16,
    pub data: [u8; 16],
}

pub(crate) const KEY_EVENT: u16 = 0x0001;
pub(crate) const MOUSE_EVENT: u16 = 0x0002;
pub(crate) const WINDOW_BUFFER_SIZE_EVENT: u16 = 0x0004;
pub(crate) const FOCUS_EVENT: u16 = 0x0010;

// dwControlKeyState bits.
const RIGHT_ALT_PRESSED: u32 = 0x0001;
const LEFT_ALT_PRESSED: u32 = 0x0002;
const RIGHT_CTRL_PRESSED: u32 = 0x0004;
const LEFT_CTRL_PRESSED: u32 = 0x0008;
const SHIFT_PRESSED: u32 = 0x0010;
const CAPSLOCK_ON: u32 = 0x0080;

// dwButtonState bits.
const FROM_LEFT_1ST_BUTTON_PRESSED: u32 = 0x0001;
const RIGHTMOST_BUTTON_PRESSED: u32 = 0x0002;
const FROM_LEFT_2ND_BUTTON_PRESSED: u32 = 0x0004;
const FROM_LEFT_3RD_BUTTON_PRESSED: u32 = 0x0008;
const FROM_LEFT_4TH_BUTTON_PRESSED: u32 = 0x0010;

// dwEventFlags values.
const PRESS_OR_RELEASE: u32 = 0x0000;
const MOUSE_MOVED: u32 = 0x0001;
const DOUBLE_CLICK: u32 = 0x0002;
const MOUSE_WHEELED: u32 = 0x0004;
const MOUSE_HWHEELED: u32 = 0x0008;

// Virtual keys crossterm maps by code.
const VK_BACK: i32 = 0x08;
const VK_TAB: i32 = 0x09;
const VK_RETURN: i32 = 0x0D;
const VK_SHIFT: i32 = 0x10;
const VK_CONTROL: i32 = 0x11;
const VK_MENU: i32 = 0x12;
const VK_ESCAPE: i32 = 0x1B;
const VK_PRIOR: i32 = 0x21;
const VK_NEXT: i32 = 0x22;
const VK_END: i32 = 0x23;
const VK_HOME: i32 = 0x24;
const VK_LEFT: i32 = 0x25;
const VK_UP: i32 = 0x26;
const VK_RIGHT: i32 = 0x27;
const VK_DOWN: i32 = 0x28;
const VK_INSERT: i32 = 0x2D;
const VK_DELETE: i32 = 0x2E;
const VK_NUMPAD0: i32 = 0x60;
const VK_NUMPAD9: i32 = 0x69;
const VK_F1: i32 = 0x70;
const VK_F24: i32 = 0x87;

/// The fields of a `KEY_EVENT_RECORD` (`repeat_count` is not used, as in
/// crossterm).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KeyRecord {
    pub key_down: bool,
    pub vk: u16,
    pub scan: u16,
    pub u_char: u16,
    pub ctrl_state: u32,
}

/// The fields of a `MOUSE_EVENT_RECORD`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MouseRecord {
    pub x: i16,
    pub y: i16,
    pub buttons: u32,
    pub ctrl_state: u32,
    pub flags: u32,
}

impl RawRecord {
    pub(crate) fn key(&self) -> Option<KeyRecord> {
        if self.event_type != KEY_EVENT {
            return None;
        }
        let d = &self.data;
        let u16_at = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
        // BOOL bKeyDown; WORD wRepeatCount; WORD wVirtualKeyCode;
        // WORD wVirtualScanCode; WCHAR uChar; DWORD dwControlKeyState.
        Some(KeyRecord {
            key_down: u32_at(0) != 0,
            vk: u16_at(6),
            scan: u16_at(8),
            u_char: u16_at(10),
            ctrl_state: u32_at(12),
        })
    }

    pub(crate) fn mouse(&self) -> Option<MouseRecord> {
        if self.event_type != MOUSE_EVENT {
            return None;
        }
        let d = &self.data;
        let u32_at = |i: usize| u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
        // COORD dwMousePosition; DWORD dwButtonState; DWORD dwControlKeyState;
        // DWORD dwEventFlags.
        Some(MouseRecord {
            x: i16::from_le_bytes([d[0], d[1]]),
            y: i16::from_le_bytes([d[2], d[3]]),
            buttons: u32_at(4),
            ctrl_state: u32_at(8),
            flags: u32_at(12),
        })
    }

    fn focus_set(&self) -> bool {
        u32::from_le_bytes([self.data[0], self.data[1], self.data[2], self.data[3]]) != 0
    }
}

#[link(name = "kernel32")]
extern "system" {
    // Same signatures as the declarations in platform.rs and console_tap.rs.
    fn GetNumberOfConsoleInputEvents(hConsoleInput: *mut std::ffi::c_void, lpcNumberOfEvents: *mut u32) -> i32;
    fn ReadConsoleInputW(h: *mut c_void, buf: *mut c_void, len: u32, read: *mut u32) -> i32;
}

#[link(name = "user32")]
extern "system" {
    // Same signatures as the declarations in confirm.rs and platform.rs.
    fn GetForegroundWindow() -> isize;
    fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    fn GetKeyboardLayout(thread: u32) -> isize;
    fn ToUnicodeEx(
        vk: u32,
        scan: u32,
        key_state: *const u8,
        buf: *mut u16,
        buf_len: i32,
        flags: u32,
        hkl: isize,
    ) -> i32;
}

/// crossterm's `KeyModifiers::from(&ControlKeyState)`.
pub(crate) fn modifiers(state: u32) -> KeyModifiers {
    let mut m = KeyModifiers::empty();
    if state & SHIFT_PRESSED != 0 {
        m |= KeyModifiers::SHIFT;
    }
    if state & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0 {
        m |= KeyModifiers::CONTROL;
    }
    if state & (LEFT_ALT_PRESSED | RIGHT_ALT_PRESSED) != 0 {
        m |= KeyModifiers::ALT;
    }
    m
}

enum CharCase {
    LowerCase,
    UpperCase,
}

fn try_ensure_char_case(ch: char, desired_case: CharCase) -> char {
    match desired_case {
        CharCase::LowerCase if ch.is_uppercase() => {
            let mut iter = ch.to_lowercase();
            let ch_lower = iter.next().unwrap();
            if iter.next().is_none() { ch_lower } else { ch }
        }
        CharCase::UpperCase if ch.is_lowercase() => {
            let mut iter = ch.to_uppercase();
            let ch_upper = iter.next().unwrap();
            if iter.next().is_none() { ch_upper } else { ch }
        }
        _ => ch,
    }
}

/// crossterm's `get_char_for_key`: the character the key makes on the
/// foreground window's keyboard layout, cased by Shift and Caps Lock.
fn get_char_for_key(k: &KeyRecord) -> Option<char> {
    let key_state = [0u8; 256];
    // crossterm declares this as `[0u16, 16]`, a two element array, and
    // passes its length: ToUnicodeEx gets room for two units. Kept.
    let mut utf16_buf = [0u16, 16];
    let dont_change_kernel_keyboard_state = 0x4;
    let ret = unsafe {
        let foreground_window = GetForegroundWindow();
        let foreground_thread = GetWindowThreadProcessId(foreground_window, std::ptr::null_mut());
        let layout = GetKeyboardLayout(foreground_thread);
        ToUnicodeEx(
            k.vk as u32,
            k.scan as u32,
            key_state.as_ptr(),
            utf16_buf.as_mut_ptr(),
            utf16_buf.len() as i32,
            dont_change_kernel_keyboard_state,
            layout,
        )
    };
    if ret < 1 {
        return None;
    }
    let mut ch_iter = std::char::decode_utf16(utf16_buf.into_iter().take(ret as usize));
    let mut ch = ch_iter.next()?.ok()?;
    if ch_iter.next().is_some() {
        return None;
    }
    let is_shift_pressed = k.ctrl_state & SHIFT_PRESSED != 0;
    let is_capslock_on = k.ctrl_state & CAPSLOCK_ON != 0;
    let desired_case = if is_shift_pressed ^ is_capslock_on { CharCase::UpperCase } else { CharCase::LowerCase };
    ch = try_ensure_char_case(ch, desired_case);
    Some(ch)
}

pub(crate) enum WindowsKeyEvent {
    KeyEvent(KeyEvent),
    Surrogate(u16),
}

/// crossterm's `parse_key_event_record`. `char_for_key` is
/// [`get_char_for_key`] in the client; the unit tests pass their own.
pub(crate) fn parse_key_record(
    k: &KeyRecord,
    char_for_key: &dyn Fn(&KeyRecord) -> Option<char>,
) -> Option<WindowsKeyEvent> {
    let modifiers = modifiers(k.ctrl_state);
    let virtual_key_code = k.vk as i32;
    let kind = if k.key_down { KeyEventKind::Press } else { KeyEventKind::Release };

    // An Alt release carrying a u_char is an Alt code.
    let is_alt_code = virtual_key_code == VK_MENU && !k.key_down && k.u_char != 0;
    if is_alt_code {
        return match k.u_char {
            surrogate @ 0xD800..=0xDFFF => Some(WindowsKeyEvent::Surrogate(surrogate)),
            unicode_scalar_value => {
                let ch = std::char::from_u32(unicode_scalar_value as u32).unwrap();
                Some(WindowsKeyEvent::KeyEvent(KeyEvent::new_with_kind(KeyCode::Char(ch), modifiers, kind)))
            }
        };
    }

    // No events for numpad digits typed as part of an Alt code.
    let is_numpad_numeric_key = (VK_NUMPAD0..=VK_NUMPAD9).contains(&virtual_key_code);
    let is_only_alt_modifier = modifiers.contains(KeyModifiers::ALT)
        && !modifiers.contains(KeyModifiers::SHIFT | KeyModifiers::CONTROL);
    if is_only_alt_modifier && is_numpad_numeric_key {
        return None;
    }

    let parse_result = match virtual_key_code {
        VK_SHIFT | VK_CONTROL | VK_MENU => None,
        VK_BACK => Some(KeyCode::Backspace),
        VK_ESCAPE => Some(KeyCode::Esc),
        VK_RETURN => Some(KeyCode::Enter),
        VK_F1..=VK_F24 => Some(KeyCode::F((k.vk - 111) as u8)),
        VK_LEFT => Some(KeyCode::Left),
        VK_UP => Some(KeyCode::Up),
        VK_RIGHT => Some(KeyCode::Right),
        VK_DOWN => Some(KeyCode::Down),
        VK_PRIOR => Some(KeyCode::PageUp),
        VK_NEXT => Some(KeyCode::PageDown),
        VK_HOME => Some(KeyCode::Home),
        VK_END => Some(KeyCode::End),
        VK_DELETE => Some(KeyCode::Delete),
        VK_INSERT => Some(KeyCode::Insert),
        VK_TAB if modifiers.contains(KeyModifiers::SHIFT) => Some(KeyCode::BackTab),
        VK_TAB => Some(KeyCode::Tab),
        _ => match k.u_char {
            0x00..=0x1f => char_for_key(k).map(KeyCode::Char),
            surrogate @ 0xD800..=0xDFFF => return Some(WindowsKeyEvent::Surrogate(surrogate)),
            unicode_scalar_value => {
                let ch = std::char::from_u32(unicode_scalar_value as u32).unwrap();
                Some(KeyCode::Char(ch))
            }
        },
    };

    parse_result.map(|code| WindowsKeyEvent::KeyEvent(KeyEvent::new_with_kind(code, modifiers, kind)))
}

/// crossterm's `handle_key_event`, with its surrogate buffer.
pub(crate) fn key_event(
    k: &KeyRecord,
    surrogate_buffer: &mut Option<u16>,
    char_for_key: &dyn Fn(&KeyRecord) -> Option<char>,
) -> Option<Event> {
    match parse_key_record(k, char_for_key)? {
        WindowsKeyEvent::KeyEvent(ev) => {
            *surrogate_buffer = None;
            Some(Event::Key(ev))
        }
        WindowsKeyEvent::Surrogate(new_surrogate) => {
            let ch = match *surrogate_buffer {
                Some(buffered) => {
                    *surrogate_buffer = None;
                    std::char::decode_utf16([buffered, new_surrogate]).next().unwrap().ok()
                }
                None => {
                    *surrogate_buffer = Some(new_surrogate);
                    None
                }
            }?;
            Some(Event::Key(KeyEvent::new(KeyCode::Char(ch), modifiers(k.ctrl_state))))
        }
    }
}

/// crossterm's `MouseButtonsPressed`.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MouseButtonsPressed {
    pub left: bool,
    pub right: bool,
    pub middle: bool,
}

fn left_button(b: u32) -> bool { b & FROM_LEFT_1ST_BUTTON_PRESSED != 0 }
fn right_button(b: u32) -> bool {
    b & (RIGHTMOST_BUTTON_PRESSED | FROM_LEFT_3RD_BUTTON_PRESSED | FROM_LEFT_4TH_BUTTON_PRESSED) != 0
}
fn middle_button(b: u32) -> bool { b & FROM_LEFT_2ND_BUTTON_PRESSED != 0 }

/// crossterm's `parse_mouse_event_record`, with the row already made
/// relative to the window (`parse_relative_y`).
pub(crate) fn mouse_event(m: &MouseRecord, row: u16, pressed: &MouseButtonsPressed) -> Option<Event> {
    let state = m.buttons as i32;
    let b = m.buttons;
    let kind = match m.flags {
        PRESS_OR_RELEASE | DOUBLE_CLICK => {
            if left_button(b) && !pressed.left {
                Some(MouseEventKind::Down(MouseButton::Left))
            } else if !left_button(b) && pressed.left {
                Some(MouseEventKind::Up(MouseButton::Left))
            } else if right_button(b) && !pressed.right {
                Some(MouseEventKind::Down(MouseButton::Right))
            } else if !right_button(b) && pressed.right {
                Some(MouseEventKind::Up(MouseButton::Right))
            } else if middle_button(b) && !pressed.middle {
                Some(MouseEventKind::Down(MouseButton::Middle))
            } else if !middle_button(b) && pressed.middle {
                Some(MouseEventKind::Up(MouseButton::Middle))
            } else {
                None
            }
        }
        MOUSE_MOVED => {
            let button = if right_button(b) {
                MouseButton::Right
            } else if middle_button(b) {
                MouseButton::Middle
            } else {
                MouseButton::Left
            };
            if state == 0 { Some(MouseEventKind::Moved) } else { Some(MouseEventKind::Drag(button)) }
        }
        MOUSE_WHEELED => {
            if state < 0 {
                Some(MouseEventKind::ScrollDown)
            } else if state > 0 {
                Some(MouseEventKind::ScrollUp)
            } else {
                None
            }
        }
        MOUSE_HWHEELED => {
            if state < 0 {
                Some(MouseEventKind::ScrollLeft)
            } else if state > 0 {
                Some(MouseEventKind::ScrollRight)
            } else {
                None
            }
        }
        _ => None,
    };
    kind.map(|kind| Event::Mouse(MouseEvent { kind, column: m.x as u16, row, modifiers: modifiers(m.ctrl_state) }))
}

/// The reader's state between calls: the records read but not yet turned
/// into events, and the decoding state crossterm keeps between records.
#[derive(Default)]
pub(crate) struct Decoder {
    queue: VecDeque<RawRecord>,
    tap: ConsoleTap,
    surrogate: Option<u16>,
    buttons: MouseButtonsPressed,
}

/// What the decoder needs from the console besides the records.
pub(crate) trait Screen {
    /// The top row of the visible window in the screen buffer
    /// (crossterm's `parse_relative_y`); `None` when it cannot be read.
    fn window_top(&self) -> Option<i16>;
    /// The visible window's size (crossterm's `terminal_size()` plus one).
    fn window_size(&self) -> Option<(u16, u16)>;
    /// `get_char_for_key`.
    fn char_for_key(&self, k: &KeyRecord) -> Option<char>;
}

impl Decoder {
    pub(crate) fn push(&mut self, recs: &[RawRecord]) {
        self.queue.extend(recs.iter().copied());
    }

    pub(crate) fn has_queued(&self) -> bool {
        !self.queue.is_empty()
    }

    /// The next event the queued records make, decoding as many records as
    /// that takes; `None` once the queue is used up without one.
    pub(crate) fn next(&mut self, screen: &dyn Screen) -> Option<Event> {
        while let Some(rec) = self.queue.pop_front() {
            if let Some(ev) = self.decode(&rec, screen) {
                return Some(ev);
            }
        }
        None
    }

    fn decode(&mut self, rec: &RawRecord, screen: &dyn Screen) -> Option<Event> {
        match rec.event_type {
            KEY_EVENT => {
                let k = rec.key()?;
                // The #742 tap first, as it peeked each record before.
                let tap_rec = KeyRec { key_down: k.key_down, vk: k.vk, u_char: k.u_char, ctrl_state: k.ctrl_state };
                match self.tap.classify(Some(tap_rec)) {
                    Verdict::Consumed(ev) => {
                        crate::debug_log::input_log(
                            "tap",
                            &format!(
                                "{} vk=0x{:02X} uChar=0x{:04X} -> {:?}",
                                if k.key_down { "down" } else { "up" }, k.vk, k.u_char, ev
                            ),
                        );
                        ev
                    }
                    Verdict::NotOurs => key_event(&k, &mut self.surrogate, &|k| screen.char_for_key(k)),
                }
            }
            MOUSE_EVENT => {
                let m = rec.mouse()?;
                // crossterm drops a mouse record whose window it cannot read,
                // and still takes its button state.
                let ev = screen
                    .window_top()
                    .and_then(|top| mouse_event(&m, (m.y - top) as u16, &self.buttons));
                self.buttons = MouseButtonsPressed {
                    left: left_button(m.buttons),
                    right: right_button(m.buttons),
                    middle: middle_button(m.buttons),
                };
                ev
            }
            WINDOW_BUFFER_SIZE_EVENT => {
                let (w, h) = screen.window_size()?;
                Some(Event::Resize(w, h))
            }
            FOCUS_EVENT => Some(if rec.focus_set() { Event::FocusGained } else { Event::FocusLost }),
            // MENU_EVENT and anything else: crossterm makes nothing of them.
            _ => None,
        }
    }
}

/// The real console: the active screen buffer's window, read the way
/// crossterm_winapi's `ScreenBuffer::current()` reads it (`CONOUT$` opened
/// fresh, `GetConsoleScreenBufferInfo`), and the keyboard layout through
/// ToUnicodeEx.
struct RealScreen;

/// The visible window of the active screen buffer: (left, top, right, bottom).
fn screen_window() -> Option<(i16, i16, i16, i16)> {
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Console::{GetConsoleScreenBufferInfo, CONSOLE_SCREEN_BUFFER_INFO};
    let name: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
    unsafe {
        let h = CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            return None;
        }
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
        let ok = GetConsoleScreenBufferInfo(h, &mut info);
        CloseHandle(h);
        if ok == 0 {
            return None;
        }
        let w = info.srWindow;
        Some((w.Left, w.Top, w.Right, w.Bottom))
    }
}

impl Screen for RealScreen {
    fn window_top(&self) -> Option<i16> {
        Some(screen_window()?.1)
    }
    fn window_size(&self) -> Option<(u16, u16)> {
        // crossterm_winapi's terminal_size() is right - left and bottom - top;
        // crossterm adds one to each.
        let (l, t, r, b) = screen_window()?;
        Some(((r - l) as i32 as u16 + 1, (b - t) as i32 as u16 + 1))
    }
    fn char_for_key(&self, k: &KeyRecord) -> Option<char> {
        get_char_for_key(k)
    }
}

thread_local! {
    static DECODER: RefCell<Decoder> = RefCell::new(Decoder::default());
}

/// Records taken in one read, at most. 512 covers a 256 character paste in
/// one call and a long one in a few.
const BATCH: usize = 512;

/// Read everything the console has queued, up to [`BATCH`] records, into the
/// decoder. Returns how many records were read.
fn fill(dec: &mut Decoder) -> usize {
    let Some(h) = crate::ssh_input::frame_wake::conin() else { return 0 };
    let mut n: u32 = 0;
    if unsafe { GetNumberOfConsoleInputEvents(h, &mut n) } == 0 || n == 0 {
        return 0;
    }
    let want = (n as usize).min(BATCH);
    let mut buf: Vec<RawRecord> = vec![RawRecord { event_type: 0, _pad: 0, data: [0; 16] }; want];
    let mut got: u32 = 0;
    // Never blocks: at least `want` records are queued, and this thread is
    // the console's only reader.
    let ok = unsafe { ReadConsoleInputW(h, buf.as_mut_ptr() as *mut c_void, want as u32, &mut got) };
    if ok == 0 {
        return 0;
    }
    buf.truncate(got as usize);
    dec.push(&buf);
    got as usize
}

/// The next console input event, reading the console only when the records
/// read before are used up. `None` when nothing is queued anywhere.
pub(crate) fn next_event() -> Option<Event> {
    DECODER.with(|d| {
        let mut d = d.borrow_mut();
        loop {
            if let Some(ev) = d.next(&RealScreen) {
                return Some(ev);
            }
            if fill(&mut d) == 0 {
                return None;
            }
        }
    })
}

/// Records already read from the console but not yet handed out as events.
/// A wait on the console handle does not see them.
pub(crate) fn has_queued() -> bool {
    DECODER.with(|d| d.borrow().has_queued())
}

#[cfg(test)]
#[path = "../tests-rs/test_issue766_console_reader.rs"]
mod tests_issue766_console_reader;
