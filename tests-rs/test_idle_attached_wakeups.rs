// An attached client must not keep its server's connection threads polling.
//
// r23-bench measured an idle server with one client attached at 2.2 to 2.5
// percent of a core against 0.2 percent detached: the client's writer thread
// woke on a 5 ms recv_timeout and its reader on a 10 ms socket read timeout,
// 300 wakeups a second at the 1 ms timer period an attached server holds,
// with nothing to do on any of them.

use super::*;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[test]
fn persistent_reader_waits_long_when_nothing_is_deferred() {
    assert!(reader_read_timeout(true, false) >= Duration::from_secs(1));
}

#[test]
fn persistent_reader_keeps_the_batching_timeout_while_a_chain_is_deferred() {
    // The timeout is what releases the rest of a list held behind a
    // foreground run-shell (PR #740).
    assert_eq!(reader_read_timeout(true, true), READER_BATCH_TIMEOUT);
    assert!(READER_BATCH_TIMEOUT <= Duration::from_millis(10));
}

#[test]
fn one_shot_reader_keeps_the_batching_timeout() {
    assert_eq!(reader_read_timeout(false, false), READER_BATCH_TIMEOUT);
    assert_eq!(reader_read_timeout(false, true), READER_BATCH_TIMEOUT);
}

#[test]
fn writer_wait_blocks_while_nothing_is_owed() {
    let (tx, rx) = mpsc::channel::<crate::types::WriterWake>();
    let (done_tx, done_rx) = mpsc::channel::<Instant>();
    let h = std::thread::spawn(move || {
        let got = next_writer_wake(&rx);
        let _ = done_tx.send(Instant::now());
        got.is_some()
    });
    // A poll would come back within a few ms; nothing is owed, so it must not.
    assert!(done_rx.recv_timeout(Duration::from_millis(200)).is_err(), "the writer woke with nothing owed");
    let sent = Instant::now();
    tx.send(crate::types::WriterWake::Frame).unwrap();
    let woke = done_rx.recv_timeout(Duration::from_secs(2)).expect("the writer did not wake for a frame");
    assert!(woke.duration_since(sent) < Duration::from_millis(100));
    assert!(h.join().unwrap());
}

#[test]
fn writer_wait_ends_when_every_sender_is_gone() {
    let (tx, rx) = mpsc::channel::<crate::types::WriterWake>();
    drop(tx);
    assert!(next_writer_wake(&rx).is_none());
}

#[test]
fn a_queued_reply_wakes_the_writer() {
    let (tx, rx) = mpsc::channel::<crate::types::WriterWake>();
    let (_rtx, rrx) = mpsc::channel::<String>();
    tx.send(crate::types::WriterWake::Resp(rrx)).unwrap();
    assert!(matches!(next_writer_wake(&rx), Some(crate::types::WriterWake::Resp(_))));
}
