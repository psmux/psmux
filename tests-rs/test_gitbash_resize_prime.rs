// The Cygwin resize prime rides the pane's own input queue.
//
// Git bash and every Cygwin runtime program lose the first input record
// after their console is resized, so psmux gives such a pane two Shift
// presses (portable_pty CYGWIN_RESIZE_PRIME) to lose in place of a key.
// Written through a second handle on the pipe, they could land inside a
// paste or a key sequence the pane writer thread was still writing; written
// right at the resize, they could be read before the runtime took the size
// change in, leaving the key typed later to be lost. These tests pin that
// the resize leaves a mark on the queue and the prime is written right before
// the next input after it: behind everything queued before the resize, never
// inside it, only once however many resizes came first, not at all until
// input comes, and nowhere once the pane's writer is gone.

use super::*;

use parking_lot::{Condvar, Mutex};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PRIME: &[u8] = portable_pty::win::conpty::CYGWIN_RESIZE_PRIME;

/// A writer that blocks every write until its gate opens, recording each
/// write call separately so a split can be seen.
struct GateWriter {
    state: Arc<(Mutex<Vec<Vec<u8>>>, Condvar)>,
    open: Arc<AtomicBool>,
}

impl Write for GateWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let (lock, cv) = &*self.state;
        let mut writes = lock.lock();
        while !self.open.load(Ordering::SeqCst) {
            cv.wait(&mut writes);
        }
        writes.push(buf.to_vec());
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn no_inject() -> PasteInjector {
    Arc::new(|_, _, _| PasteInjectResult { consumed: 0, complete: false })
}

fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cond()
}

#[test]
fn resize_prime_lands_after_a_paste_queued_before_the_resize() {
    let state = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
    let open = Arc::new(AtomicBool::new(false));
    let mut w = spawn_pane_write_queue_with(
        Box::new(GateWriter { state: state.clone(), open: open.clone() }),
        no_inject(),
    );
    let mut hook = w.resize_prime_hook().expect("a queued writer offers the hook");

    // A bracketed paste queued as several items, larger than one coalesced
    // write, so the writer thread delivers it in more than one write call;
    // the first of them is stuck behind the gate when the resize happens.
    let body = vec![b'x'; WRITE_COALESCE_MAX + 4096];
    w.write_all(b"\x1b[200~").unwrap();
    w.write_all(&body[..WRITE_COALESCE_MAX]).unwrap();
    w.write_all(&body[WRITE_COALESCE_MAX..]).unwrap();
    w.write_all(b"\x1b[201~").unwrap();
    hook();
    w.write_all(b"echo after\r").unwrap();

    // Open the gate under the writer's lock: the writer checks `open` and
    // starts waiting while holding it, so a store and notify made without
    // the lock can fall between its check and its wait and be lost, leaving
    // it blocked for good (49 of 200 runs before this).
    {
        let _writes = state.0.lock();
        open.store(true, Ordering::SeqCst);
    }
    state.1.notify_all();
    let mut expect = Vec::new();
    expect.extend_from_slice(b"\x1b[200~");
    expect.extend_from_slice(&body);
    expect.extend_from_slice(b"\x1b[201~");
    expect.extend_from_slice(PRIME);
    expect.extend_from_slice(b"echo after\r");
    assert!(
        wait_for(|| state.0.lock().iter().map(|v| v.len()).sum::<usize>() >= expect.len()),
        "the queue did not drain"
    );
    let writes = state.0.lock();
    assert!(writes.len() > 1, "the paste should take more than one write call");
    let got: Vec<u8> = writes.concat();
    assert_eq!(got.len(), expect.len());
    assert!(got == expect, "the prime must follow the whole paste, before the later keys");
}

/// The prime waits for input: a resize alone writes nothing, and the input
/// that follows gets one prime, in a write of its own just before it, however
/// many resizes came first. Then input without a resize gets none.
#[test]
fn resize_prime_waits_for_the_next_input_and_comes_once() {
    let state = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
    let open = Arc::new(AtomicBool::new(true));
    let mut w = spawn_pane_write_queue_with(
        Box::new(GateWriter { state: state.clone(), open }),
        no_inject(),
    );
    let mut hook = w.resize_prime_hook().unwrap();
    w.write_all(b"before").unwrap();
    assert!(wait_for(|| state.0.lock().len() == 1), "the first input should be written");
    hook();
    hook();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(state.0.lock().len(), 1, "a resize alone must write nothing");
    w.write_all(b"e").unwrap();
    assert!(wait_for(|| state.0.lock().len() >= 3), "the input after the resize should be written");
    w.write_all(b"cho").unwrap();
    assert!(wait_for(|| state.0.lock().len() >= 4), "later input should be written");
    std::thread::sleep(Duration::from_millis(100));
    let writes = state.0.lock();
    let want: Vec<&[u8]> = vec![b"before", PRIME, b"e", b"cho"];
    assert_eq!(writes.len(), want.len(), "got writes {:?}", writes);
    for (got, want) in writes.iter().zip(want) {
        assert_eq!(got.as_slice(), want);
    }
}

/// Two Shift presses and releases: one pair, written right after a resize,
/// still let the typed key go in 21 of 600 runs on a bare ConPTY when the
/// key followed at once; two pairs in 0 of 480.
#[test]
fn resize_prime_is_two_shift_presses() {
    let pair: &[u8] = b"\x1b[16;42;0;1;16;1_\x1b[16;42;0;0;16;1_";
    assert_eq!(PRIME, [pair, pair].concat().as_slice());
}

#[test]
fn resize_prime_is_dropped_once_the_pane_writer_is_gone() {
    let state = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
    let open = Arc::new(AtomicBool::new(true));
    let w = spawn_pane_write_queue_with(
        Box::new(GateWriter { state: state.clone(), open }),
        no_inject(),
    );
    let mut hook = w.resize_prime_hook().unwrap();
    drop(w);
    hook();
    std::thread::sleep(Duration::from_millis(100));
    assert!(state.0.lock().is_empty(), "nothing may reach a pane whose writer was dropped");
}

/// Writers that cannot keep the prime in order offer no hook, so a pane
/// built on one is never primed.
#[test]
fn writer_without_a_queue_offers_no_hook() {
    let sink = std::io::sink();
    assert!(PaneInputSink::resize_prime_hook(&sink).is_none());
}
