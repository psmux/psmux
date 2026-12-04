// Keystroke echo: the client asked the console for its size three times per
// frame, each time the way crossterm does it (open CONOUT$, read, close).
//
// Measured in a Hyper-V guest (psmux-s5) with PSMUX_PTY_TRACE stages around
// each call, pwsh in the pane, 360 keys: the size check before the keys are
// sent 0.20 ms median, ratatui's autoresize inside draw 0.13 ms, the cursor
// settle after draw 0.15 ms. Open + read + close took 196 us
// median against 54 us for a read on a handle already open (a standalone C#
// probe in the same guest).
//
// The backend now reads the size once when a frame begins and answers every
// size question inside the frame from that read, and reads through the
// standard output handle the frames are written to, not a fresh CONOUT$.
//
// These tests count the reads through a size source of their own.

use std::sync::atomic::{AtomicU32, Ordering};

use ratatui::Terminal;

use crate::platform::PsmuxBackend;

fn sink() -> Vec<u8> {
    Vec::new()
}

#[test]
fn a_frame_reads_the_console_size_once() {
    static READS: AtomicU32 = AtomicU32::new(0);
    fn source() -> Option<(u16, u16)> {
        READS.fetch_add(1, Ordering::SeqCst);
        Some((100, 30))
    }
    if crate::platform::pipe_term_size().is_some() {
        // A pipe client answers from its own size, never the console.
        return;
    }
    let mut term = Terminal::new(PsmuxBackend::with_size_source(sink(), source)).unwrap();
    let after_new = READS.load(Ordering::SeqCst);

    // The frame as client.rs drives it: begin, draw (autoresize asks), the
    // cursor settle asks, end.
    term.backend_mut().begin_frame();
    term.draw(|f| {
        assert_eq!(f.area().width, 100);
        assert_eq!(f.area().height, 30);
    })
    .unwrap();
    let settle = term.size().unwrap();
    assert_eq!((settle.width, settle.height), (100, 30));
    term.backend_mut().end_frame().unwrap();

    assert_eq!(
        READS.load(Ordering::SeqCst) - after_new,
        1,
        "one console read per frame, however many times the frame asks"
    );
}

#[test]
fn outside_a_frame_every_size_question_reads_the_console() {
    static READS: AtomicU32 = AtomicU32::new(0);
    fn source() -> Option<(u16, u16)> {
        READS.fetch_add(1, Ordering::SeqCst);
        Some((80, 24))
    }
    if crate::platform::pipe_term_size().is_some() {
        return;
    }
    let term = Terminal::new(PsmuxBackend::with_size_source(sink(), source)).unwrap();
    let before = READS.load(Ordering::SeqCst);
    let _ = term.size().unwrap();
    let _ = term.size().unwrap();
    assert_eq!(READS.load(Ordering::SeqCst) - before, 2, "the resize check between frames is never served stale");
}

#[test]
fn a_resize_between_frames_reaches_the_next_frame() {
    static COLS: AtomicU32 = AtomicU32::new(80);
    fn source() -> Option<(u16, u16)> {
        Some((COLS.load(Ordering::SeqCst) as u16, 24))
    }
    if crate::platform::pipe_term_size().is_some() {
        return;
    }
    let mut term = Terminal::new(PsmuxBackend::with_size_source(sink(), source)).unwrap();

    term.backend_mut().begin_frame();
    term.draw(|f| assert_eq!(f.area().width, 80)).unwrap();
    term.backend_mut().end_frame().unwrap();

    // The window is resized after the frame ended.
    COLS.store(132, Ordering::SeqCst);
    assert_eq!(term.size().unwrap().width, 132, "the check before the next keys sees it");

    term.backend_mut().begin_frame();
    term.draw(|f| assert_eq!(f.area().width, 132, "the next frame is drawn at the new size")).unwrap();
    term.backend_mut().end_frame().unwrap();
}

#[test]
fn a_frame_keeps_the_size_it_began_with() {
    static COLS: AtomicU32 = AtomicU32::new(90);
    fn source() -> Option<(u16, u16)> {
        Some((COLS.load(Ordering::SeqCst) as u16, 24))
    }
    if crate::platform::pipe_term_size().is_some() {
        return;
    }
    let mut term = Terminal::new(PsmuxBackend::with_size_source(sink(), source)).unwrap();
    term.backend_mut().begin_frame();
    // A resize that lands while the frame is being drawn: the frame is laid
    // out and its cursor settled against one size, and the next read after
    // the frame picks the new one up.
    COLS.store(70, Ordering::SeqCst);
    term.draw(|f| assert_eq!(f.area().width, 90)).unwrap();
    assert_eq!(term.size().unwrap().width, 90);
    term.backend_mut().end_frame().unwrap();
    assert_eq!(term.size().unwrap().width, 70);
}
