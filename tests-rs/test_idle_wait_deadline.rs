// The idle client's wait: until its earliest timer deadline, never shorter than
// the old flat poll and never longer than the dump-state floor.

use crate::client::{idle_wait_ms, input_poll_ms, IDLE_FLOOR_MS, IDLE_POLL_MS};

#[test]
fn nothing_armed_waits_for_the_dump_floor() {
    assert_eq!(idle_wait_ms(&[]), IDLE_FLOOR_MS);
    assert_eq!(idle_wait_ms(&[None, None]), IDLE_FLOOR_MS);
}

#[test]
fn earliest_deadline_wins() {
    assert_eq!(idle_wait_ms(&[Some(900), Some(340), None, Some(500)]), 340);
}

#[test]
fn never_shorter_than_the_old_poll() {
    // A deadline already due, or due in a few ms, waits one old poll interval:
    // the loop can never wake more often than it did before.
    assert_eq!(idle_wait_ms(&[Some(0)]), IDLE_POLL_MS);
    assert_eq!(idle_wait_ms(&[Some(3), Some(800)]), IDLE_POLL_MS);
}

#[test]
fn never_longer_than_the_dump_floor() {
    assert_eq!(idle_wait_ms(&[Some(5000)]), IDLE_FLOOR_MS);
}

#[test]
fn only_the_idle_arm_returns_the_idle_poll() {
    // The loop swaps in idle_wait_ms only when input_poll_ms returns
    // IDLE_POLL_MS, so no active arm may return that value.
    assert_eq!(input_poll_ms(false, false, None, false, false, false, 0), IDLE_POLL_MS);
    for since in 0..20u64 {
        assert_ne!(input_poll_ms(false, false, None, false, false, true, since), IDLE_POLL_MS);
    }
    assert_ne!(input_poll_ms(true, false, None, false, false, false, 0), IDLE_POLL_MS);
    assert_ne!(input_poll_ms(false, true, None, false, false, false, 0), IDLE_POLL_MS);
    assert_ne!(input_poll_ms(false, false, Some(0), false, false, false, 0), IDLE_POLL_MS);
    assert_ne!(input_poll_ms(false, false, None, true, false, false, 0), IDLE_POLL_MS);
    assert_ne!(input_poll_ms(false, false, None, false, true, false, 0), IDLE_POLL_MS);
}
