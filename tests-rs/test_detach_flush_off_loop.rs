// A detach must not stop the server.
//
// The detach arms of the server loop queued DETACH for the client and then
// slept 50 ms ON THE LOOP before shutting the client's stream, so that the
// writer thread had time to flush it. For those 50 ms no pane output was read,
// no other client got a frame and no command was answered: `detach-client`
// took ~80 ms where every other one shot command takes ~28 (4 vCPU guest,
// n=10). The writer now closes the connection itself as soon as the DETACH is
// out, a queued directive wakes it at once, and the stream shutdown that backs
// a stuck writer runs on a thread of its own.

use super::*;
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

fn loopback_pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let addr = listener.local_addr().expect("local addr");
    let peer = TcpStream::connect(addr).expect("connect to loopback listener");
    let (server_side, _) = listener.accept().expect("accept loopback connection");
    let timeout = Some(Duration::from_secs(2));
    server_side.set_read_timeout(timeout).ok();
    peer.set_read_timeout(timeout).ok();
    (server_side, peer)
}

fn peer_sees_eof(peer: &mut TcpStream) -> bool {
    let mut buf = [0u8; 16];
    matches!(peer.read(&mut buf), Ok(0) | Err(_))
}

#[test]
fn only_detach_directives_end_the_connection() {
    assert!(is_final_directive("DETACH"));
    assert!(is_final_directive("DETACH-KILL-PARENT"));
    for d in ["SWITCH foo", "DETACH ", "PASTE", "", "detach"] {
        assert!(!is_final_directive(d), "{:?} must leave the connection open", d);
    }
}

#[test]
fn shutdown_after_flush_does_not_block_the_caller_and_closes_when_the_writer_goes() {
    const CID: u64 = 931_001_001;
    let (server_side, mut peer) = loopback_pair();
    register_persistent_stream(CID, &server_side);
    let _rx = register_directive_channel(CID);

    let t = Instant::now();
    shutdown_client_stream_after_flush(CID);
    let took = t.elapsed();
    assert!(
        took < Duration::from_millis(5),
        "the caller is the server loop and must not wait for the flush (took {:?})",
        took
    );

    // The writer flushed DETACH and returned: its guard drops the channel.
    remove_directive_channel(CID);
    let t = Instant::now();
    while has_persistent_stream(CID) && t.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!has_persistent_stream(CID), "the stream must be shut once the writer is gone");
    assert!(
        t.elapsed() < DETACH_FLUSH_BUDGET,
        "a writer that is done must not be waited out to the budget ({:?})",
        t.elapsed()
    );
    assert!(peer_sees_eof(&mut peer), "the client must see the connection end");
}

#[test]
fn a_stuck_writer_is_cut_off_after_the_flush_budget() {
    const CID: u64 = 931_001_002;
    let (server_side, mut peer) = loopback_pair();
    register_persistent_stream(CID, &server_side);
    let _rx = register_directive_channel(CID); // never drained, never removed

    shutdown_client_stream_after_flush(CID);
    let t = Instant::now();
    while has_persistent_stream(CID) && t.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!has_persistent_stream(CID), "the backstop must still close the stream");
    assert!(peer_sees_eof(&mut peer), "the client must see the connection end");
    remove_directive_channel(CID);
}

#[test]
fn a_queued_directive_wakes_the_writer_at_once() {
    const CID: u64 = 931_001_003;
    let (poke_tx, poke_rx) = std::sync::mpsc::channel::<WriterWake>();
    let _slot = register_frame_channel(CID, poke_tx);
    let rx = register_directive_channel(CID);

    assert!(send_directive_to_client(CID, "DETACH"));
    assert_eq!(rx.try_recv().ok().as_deref(), Some("DETACH"));
    match poke_rx.recv_timeout(Duration::from_millis(100)) {
        Ok(WriterWake::Frame) => {}
        Ok(WriterWake::Resp(_)) => panic!("a directive must wake the writer with a Frame poke"),
        Err(e) => panic!("the writer was not woken for the directive: {:?}", e),
    }
    shutdown_client_stream(CID);
}
