// Issue #766: the client reads every queued console record in one batch and
// decodes it itself (console_reader.rs): the #742 tap first, then a port of
// crossterm 0.29's windows parser. These pin the port to crossterm's
// decisions, record by record, and the batch to the order the records came in.

use super::*;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEventKind};

struct FakeScreen {
    top: i16,
    size: (u16, u16),
}

impl Screen for FakeScreen {
    fn window_top(&self) -> Option<i16> { Some(self.top) }
    fn window_size(&self) -> Option<(u16, u16)> { Some(self.size) }
    // What ToUnicodeEx gives on a US layout for the keys used below.
    fn char_for_key(&self, k: &KeyRecord) -> Option<char> {
        match k.vk {
            0x41..=0x5A => Some((b'a' + (k.vk - 0x41) as u8) as char),
            0x30..=0x39 => Some((b'0' + (k.vk - 0x30) as u8) as char),
            _ => None,
        }
    }
}

const SCREEN: FakeScreen = FakeScreen { top: 0, size: (120, 30) };

fn raw_key(down: bool, vk: u16, u: u16, ctrl: u32) -> RawRecord {
    let mut d = [0u8; 16];
    d[0..4].copy_from_slice(&(down as u32).to_le_bytes());
    d[4..6].copy_from_slice(&1u16.to_le_bytes());
    d[6..8].copy_from_slice(&vk.to_le_bytes());
    d[8..10].copy_from_slice(&0u16.to_le_bytes());
    d[10..12].copy_from_slice(&u.to_le_bytes());
    d[12..16].copy_from_slice(&ctrl.to_le_bytes());
    RawRecord { event_type: KEY_EVENT, _pad: 0, data: d }
}

fn raw_mouse(x: i16, y: i16, buttons: u32, flags: u32) -> RawRecord {
    let mut d = [0u8; 16];
    d[0..2].copy_from_slice(&x.to_le_bytes());
    d[2..4].copy_from_slice(&y.to_le_bytes());
    d[4..8].copy_from_slice(&buttons.to_le_bytes());
    d[8..12].copy_from_slice(&0u32.to_le_bytes());
    d[12..16].copy_from_slice(&flags.to_le_bytes());
    RawRecord { event_type: MOUSE_EVENT, _pad: 0, data: d }
}

fn press(code: KeyCode, m: KeyModifiers) -> Event {
    Event::Key(KeyEvent { code, modifiers: m, kind: KeyEventKind::Press, state: KeyEventState::empty() })
}

fn release(code: KeyCode, m: KeyModifiers) -> Event {
    Event::Key(KeyEvent { code, modifiers: m, kind: KeyEventKind::Release, state: KeyEventState::empty() })
}

fn decode_all(recs: &[RawRecord], screen: &FakeScreen) -> Vec<Event> {
    let mut d = Decoder::default();
    d.push(recs);
    let mut out = Vec::new();
    while let Some(ev) = d.next(screen) {
        out.push(ev);
    }
    assert!(!d.has_queued());
    out
}

#[test]
fn record_layout_is_the_win32_one() {
    let r = raw_key(true, 0x41, 'a' as u16, 0x0010);
    assert_eq!(r.key(), Some(KeyRecord { key_down: true, vk: 0x41, scan: 0, u_char: 'a' as u16, ctrl_state: 0x10 }));
    assert_eq!(std::mem::size_of::<RawRecord>(), 20, "INPUT_RECORD is 20 bytes");
    let m = raw_mouse(7, -3, 0x1, 0x2);
    assert_eq!(m.mouse(), Some(MouseRecord { x: 7, y: -3, buttons: 1, ctrl_state: 0, flags: 2 }));
}

#[test]
fn ordinary_keys_decode_as_crossterm_decodes_them() {
    let none = KeyModifiers::empty();
    let shift = 0x0010;
    let ev = decode_all(
        &[
            raw_key(true, 0x10, 0, shift),          // Shift down: nothing
            raw_key(true, 0x59, 'Y' as u16, shift), // Y
            raw_key(false, 0x59, 'Y' as u16, shift),
            raw_key(false, 0x10, 0, 0),             // Shift up: nothing
            raw_key(true, 0x0D, 0x0D, 0),           // Enter
            raw_key(true, 0x09, 0x09, shift),       // Shift+Tab
            raw_key(true, 0x26, 0, 0x0100),         // Up (enhanced key)
            raw_key(true, 0x72, 0, 0),              // F3
            raw_key(true, 0x08, 0x08, 0),           // Backspace
            raw_key(true, 0x1B, 0x1B, 0),           // Esc
            raw_key(true, 0x41, 0x01, 0x0008),      // Ctrl+A: ToUnicodeEx
        ],
        &SCREEN,
    );
    assert_eq!(
        ev,
        vec![
            press(KeyCode::Char('Y'), KeyModifiers::SHIFT),
            release(KeyCode::Char('Y'), KeyModifiers::SHIFT),
            press(KeyCode::Enter, none),
            press(KeyCode::BackTab, KeyModifiers::SHIFT),
            press(KeyCode::Up, none),
            press(KeyCode::F(3), none),
            press(KeyCode::Backspace, none),
            press(KeyCode::Esc, none),
            press(KeyCode::Char('a'), KeyModifiers::CONTROL),
        ]
    );
}

#[test]
fn numpad_digits_of_an_alt_code_make_nothing_and_the_alt_release_makes_the_char() {
    let alt = 0x0002;
    let ev = decode_all(
        &[
            raw_key(true, 0x12, 0, alt),
            raw_key(true, 0x60, 0, alt),
            raw_key(false, 0x60, 0, alt),
            raw_key(true, 0x61, 0, alt),
            raw_key(false, 0x61, 0, alt),
            // Alt up with the em dash: the #742 tap decodes it as a press.
            raw_key(false, 0x12, 0x2014, 0),
        ],
        &SCREEN,
    );
    assert_eq!(ev, vec![press(KeyCode::Char('\u{2014}'), KeyModifiers::empty())]);
}

#[test]
fn a_non_bmp_char_goes_through_the_tap() {
    // down D83D, up D83D, down DE0A, up DE0A, as the console delivers U+1F60A.
    let ev = decode_all(
        &[
            raw_key(true, 0, 0xD83D, 0),
            raw_key(false, 0, 0xD83D, 0),
            raw_key(true, 0, 0xDE0A, 0),
            raw_key(false, 0, 0xDE0A, 0),
        ],
        &SCREEN,
    );
    assert_eq!(ev, vec![press(KeyCode::Char('\u{1F60A}'), KeyModifiers::empty())]);
}

#[test]
fn crossterms_own_surrogate_pairing_is_ported() {
    let mut buf = None;
    let k1 = KeyRecord { key_down: true, vk: 0xE7, scan: 0, u_char: 0xD83D, ctrl_state: 0 };
    let k2 = KeyRecord { key_down: true, vk: 0xE7, scan: 0, u_char: 0xDE0A, ctrl_state: 0 };
    assert_eq!(key_event(&k1, &mut buf, &|_| None), None);
    assert_eq!(
        key_event(&k2, &mut buf, &|_| None),
        Some(press(KeyCode::Char('\u{1F60A}'), KeyModifiers::empty()))
    );
    assert_eq!(buf, None);
}

#[test]
fn mouse_transitions_follow_the_previous_button_state() {
    let scr = FakeScreen { top: 100, size: (80, 24) };
    let ev = decode_all(
        &[
            raw_mouse(5, 110, 0x1, 0x0),         // left down
            raw_mouse(6, 111, 0x1, 0x1),         // drag left
            raw_mouse(6, 111, 0x0, 0x0),         // left up
            raw_mouse(7, 112, 0x0, 0x1),         // move
            raw_mouse(7, 112, 0x2, 0x0),         // right down
            raw_mouse(7, 112, 0x0, 0x0),         // right up
            raw_mouse(7, 112, 0x0078_0000, 0x4), // wheel up (positive)
            raw_mouse(7, 112, 0xFF88_0000, 0x4), // wheel down (negative)
            raw_mouse(7, 112, 0xFF88_0000, 0x8), // hwheel left
        ],
        &scr,
    );
    let kinds: Vec<_> = ev
        .iter()
        .map(|e| match e {
            Event::Mouse(m) => (m.kind, m.column, m.row),
            _ => panic!("{:?}", e),
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            (MouseEventKind::Down(MouseButton::Left), 5, 10),
            (MouseEventKind::Drag(MouseButton::Left), 6, 11),
            (MouseEventKind::Up(MouseButton::Left), 6, 11),
            (MouseEventKind::Moved, 7, 12),
            (MouseEventKind::Down(MouseButton::Right), 7, 12),
            (MouseEventKind::Up(MouseButton::Right), 7, 12),
            (MouseEventKind::ScrollUp, 7, 12),
            (MouseEventKind::ScrollDown, 7, 12),
            (MouseEventKind::ScrollLeft, 7, 12),
        ]
    );
}

#[test]
fn resize_and_focus_records() {
    let resize = RawRecord { event_type: WINDOW_BUFFER_SIZE_EVENT, _pad: 0, data: [0; 16] };
    let mut on = [0u8; 16];
    on[0] = 1;
    let gained = RawRecord { event_type: FOCUS_EVENT, _pad: 0, data: on };
    let lost = RawRecord { event_type: FOCUS_EVENT, _pad: 0, data: [0; 16] };
    let menu = RawRecord { event_type: 0x0008, _pad: 0, data: [0; 16] };
    let ev = decode_all(&[resize, gained, menu, lost], &SCREEN);
    assert_eq!(ev, vec![Event::Resize(120, 30), Event::FocusGained, Event::FocusLost]);
}

#[test]
fn a_paste_read_in_one_batch_comes_out_in_order_with_its_cr_last() {
    // What a ConPTY host queues for written text: each char a down and up pair
    // (VK_PACKET), then the Enter written after it.
    let mut recs = Vec::new();
    let text = "Your paste text here, a few hundred characters long. ".repeat(8);
    for c in text.encode_utf16() {
        recs.push(raw_key(true, 0xE7, c, 0));
        recs.push(raw_key(false, 0xE7, c, 0));
    }
    recs.push(raw_key(true, 0x0D, 0x0D, 0));
    recs.push(raw_key(false, 0x0D, 0x0D, 0));
    let ev = decode_all(&recs, &SCREEN);
    assert_eq!(ev.len(), recs.len());
    let typed: String = ev
        .iter()
        .filter_map(|e| match e {
            Event::Key(KeyEvent { code: KeyCode::Char(c), kind: KeyEventKind::Press, .. }) => Some(*c),
            _ => None,
        })
        .collect();
    assert_eq!(typed, text);
    assert_eq!(ev[ev.len() - 2], press(KeyCode::Enter, KeyModifiers::empty()));
}
