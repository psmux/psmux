// wait-for channel state machine (server/wait_for.rs), tmux cmd-wait-for.c.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Instant;

fn req(table: &mut HashMap<String, WaitChannel>, ch: &str, op: WaitForOp) -> Arc<Waiter> {
    let w = Waiter::new();
    apply(table, ch.to_string(), op, &w);
    w
}

#[test]
fn a_wait_queues_until_a_signal_and_the_signal_wakes_every_waiter() {
    let mut t = HashMap::new();
    let a = req(&mut t, "ch", WaitForOp::Wait);
    let b = req(&mut t, "ch", WaitForOp::Wait);
    assert_eq!(a.state(), WaitState::Queued, "nobody signalled: the wait must block");
    assert_eq!(b.state(), WaitState::Queued);
    let s = req(&mut t, "ch", WaitForOp::Signal);
    assert_eq!(s.state(), WaitState::Done);
    assert_eq!(a.state(), WaitState::Done);
    assert_eq!(b.state(), WaitState::Done);
    assert!(t.is_empty(), "a released channel leaves nothing behind");
    // The next wait waits again.
    let c = req(&mut t, "ch", WaitForOp::Wait);
    assert_eq!(c.state(), WaitState::Queued);
}

#[test]
fn a_signal_nobody_waits_for_is_latched_for_one_wait() {
    let mut t = HashMap::new();
    req(&mut t, "ch", WaitForOp::Signal);
    assert_eq!(req(&mut t, "ch", WaitForOp::Wait).state(), WaitState::Done);
    assert_eq!(req(&mut t, "ch", WaitForOp::Wait).state(), WaitState::Queued, "the latch is used up");
}

#[test]
fn a_second_unanswered_signal_drops_the_latch_as_in_tmux() {
    let mut t = HashMap::new();
    req(&mut t, "ch", WaitForOp::Signal);
    req(&mut t, "ch", WaitForOp::Signal);
    assert!(t.is_empty());
    assert_eq!(req(&mut t, "ch", WaitForOp::Wait).state(), WaitState::Queued);
}

#[test]
fn locks_hand_over_in_order_and_unlock_of_a_free_channel_fails() {
    let mut t = HashMap::new();
    assert_eq!(req(&mut t, "lk", WaitForOp::Lock).state(), WaitState::Done);
    let l1 = req(&mut t, "lk", WaitForOp::Lock);
    let l2 = req(&mut t, "lk", WaitForOp::Lock);
    assert_eq!((l1.state(), l2.state()), (WaitState::Queued, WaitState::Queued));
    req(&mut t, "lk", WaitForOp::Unlock);
    assert_eq!((l1.state(), l2.state()), (WaitState::Done, WaitState::Queued), "first come first served");
    req(&mut t, "lk", WaitForOp::Unlock);
    assert_eq!(l2.state(), WaitState::Done);
    assert_eq!(req(&mut t, "lk", WaitForOp::Unlock).state(), WaitState::Done);
    assert!(t.is_empty());
    assert_eq!(
        req(&mut t, "lk", WaitForOp::Unlock).state(),
        WaitState::Failed("channel lk not locked".to_string())
    );
    assert!(t.is_empty());
}

#[test]
fn a_cancelled_locker_is_skipped_and_never_holds_the_lock() {
    let mut t = HashMap::new();
    req(&mut t, "lk", WaitForOp::Lock);
    let dead = req(&mut t, "lk", WaitForOp::Lock);
    let live = req(&mut t, "lk", WaitForOp::Lock);
    assert_eq!(dead.cancel(), WaitState::Cancelled);
    req(&mut t, "lk", WaitForOp::Unlock);
    assert_eq!(live.state(), WaitState::Done, "the lock skips the dead locker");
    req(&mut t, "lk", WaitForOp::Unlock);
    assert!(t.is_empty(), "nothing left locked");
    // Its client gone before the server saw its -L: the lock stays free.
    let gone = Waiter::new();
    gone.cancel();
    apply(&mut t, "lk".into(), WaitForOp::Lock, &gone);
    assert!(t.is_empty());
}

#[test]
fn a_cancelled_waiter_does_not_swallow_a_signal() {
    let mut t = HashMap::new();
    let dead = req(&mut t, "ch", WaitForOp::Wait);
    dead.cancel();
    req(&mut t, "ch", WaitForOp::Signal);
    assert_eq!(dead.state(), WaitState::Cancelled);
    assert_eq!(req(&mut t, "ch", WaitForOp::Wait).state(), WaitState::Done, "the signal was latched");
}

#[test]
fn a_blocking_wait_sleeps_until_woken_and_a_gone_client_cancels_it() {
    let w = Waiter::new();
    w.set(WaitState::Queued);
    let w2 = Arc::clone(&w);
    let started = Instant::now();
    let h = thread::spawn(move || w2.wait(true, Duration::from_millis(20), &mut || false));
    thread::sleep(Duration::from_millis(150));
    assert!(!h.is_finished(), "a queued wait blocks");
    w.set(WaitState::Done);
    assert_eq!(h.join().unwrap(), WaitState::Done);
    assert!(started.elapsed() >= Duration::from_millis(150));

    let w = Waiter::new();
    w.set(WaitState::Queued);
    let gone = Arc::new(AtomicBool::new(false));
    let (w2, g2) = (Arc::clone(&w), Arc::clone(&gone));
    let h = thread::spawn(move || w2.wait(true, Duration::from_millis(20), &mut || g2.load(Ordering::SeqCst)));
    thread::sleep(Duration::from_millis(60));
    gone.store(true, Ordering::SeqCst);
    assert_eq!(h.join().unwrap(), WaitState::Cancelled);
}

#[test]
fn a_non_blocking_wait_drops_a_queued_request() {
    let mut t = HashMap::new();
    let w = req(&mut t, "ch", WaitForOp::Wait);
    assert_eq!(w.wait(false, Duration::from_millis(20), &mut || false), WaitState::Cancelled);
    req(&mut t, "ch", WaitForOp::Signal);
    assert_eq!(req(&mut t, "ch", WaitForOp::Wait).state(), WaitState::Done, "the dropped wait took nothing");
}
