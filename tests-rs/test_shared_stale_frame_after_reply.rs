// The shared server's frames reach a client in the order they were made.
//
// A connection's writer waits for a dump-state reply before it looks for
// pushed frames. The shared server queued its frames beside that reply, so a
// frame pushed just before a dump-state was answered went on the wire after
// the newer reply, and the client was left with the older screen: a clock
// that a click had closed stayed up (#1058 suite, 14 of 36 shared runs).
use super::push_to_session_clients;
use crate::types::{deregister_frame_channel, register_frame_channel};
use std::sync::mpsc;

fn session_loop() -> super::SessionLoop {
    super::SessionLoop::new(Default::default())
}

fn screen(text: &str) -> String {
    format!("{{\"layout\":\"{text}\"}}")
}

#[test]
fn an_unread_older_frame_is_replaced_by_the_newer_reply() {
    const CLIENT: u64 = 9_300_001;
    let (poke, _wakes) = mpsc::channel();
    let slot = register_frame_channel(CLIENT, poke);
    let mut lp = session_loop();
    lp.viewers.insert(CLIENT);

    push_to_session_clients(&mut lp, &mut screen("clock"), None);
    let mut reply = screen("output");
    push_to_session_clients(&mut lp, &mut reply, Some(CLIENT));

    // The writer sends the reply, then what the slot holds: that must not be
    // the older screen.
    let after_reply = slot.lock().unwrap().take();
    deregister_frame_channel(CLIENT);
    assert_eq!(reply, screen("output"));
    assert_eq!(after_reply, Some(screen("output")));
}

#[test]
fn a_frame_stays_with_the_clients_of_its_session() {
    const MINE: u64 = 9_300_002;
    const OTHER: u64 = 9_300_003;
    let (poke, _wakes) = mpsc::channel();
    let mine = register_frame_channel(MINE, poke.clone());
    let other = register_frame_channel(OTHER, poke);
    let mut lp = session_loop();
    lp.clients.insert(MINE);

    push_to_session_clients(&mut lp, &mut screen("a"), None);
    assert_eq!(mine.lock().unwrap().take(), Some(screen("a")));
    push_to_session_clients(&mut lp, &mut screen("a"), None);
    assert_eq!(mine.lock().unwrap().take(), None, "the client has this frame");
    // refresh-client and a resize forget what was given: the frame is owed.
    lp.pushed_keys.clear();
    push_to_session_clients(&mut lp, &mut screen("a"), None);
    let again = mine.lock().unwrap().take();
    let others = other.lock().unwrap().take();
    deregister_frame_channel(MINE);
    deregister_frame_channel(OTHER);
    assert_eq!(again, Some(screen("a")));
    assert_eq!(others, None, "another session's client was given this session's screen");
}
