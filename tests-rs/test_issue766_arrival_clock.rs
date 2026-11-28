// Issue #766: a CR written after a bracketed paste must stay after ESC[201~
// even where the client drains its console input more slowly than the paste
// arrived. Measured in a Hyper-V Windows 11 guest: the console host delivered
// 424 characters within 3 ms and the CR 200 ms later (no psmux,
// tests/records766.cs), but the client read the 850 records at ~0.4 ms each,
// so the CR came out of the queue right behind the paste's last character and
// the stage 2 quiet rule, measured in processing time, saw no gap.
//
// ArrivalClock stamps each record with when it was first seen queued.

use super::arrival::ArrivalClock;
use std::time::{Duration, Instant};

#[test]
fn a_cr_queued_behind_a_paste_keeps_its_own_arrival() {
    let t0 = Instant::now();
    let mut c = ArrivalClock::default();
    // The paste: 848 records queued when tracking starts.
    c.sample(848, t0);
    for i in 0..500u64 {
        c.sample(848 - i as u32, t0 + Duration::from_micros(400 * i));
        c.read_one(t0 + Duration::from_micros(400 * i));
    }
    // +200 ms: the CR (press and release) joins the queue behind the rest.
    let t200 = t0 + Duration::from_millis(200);
    c.sample(348 + 2, t200);
    for i in 500..848u64 {
        let now = t0 + Duration::from_micros(400 * i);
        c.sample((848 - i) as u32 + 2, now);
        c.read_one(now);
    }
    // Every paste record arrived at t0: no gap between them.
    assert_eq!(c.gap_before_last(), Some(Duration::ZERO));
    // The CR's press, read at about +340 ms, arrived at +200 ms.
    let now = t0 + Duration::from_millis(340);
    c.sample(2, now);
    c.read_one(now);
    assert_eq!(c.gap_before_last(), Some(Duration::from_millis(200)), "the CR keeps the 200 ms gap the user made");
}

#[test]
fn records_read_as_they_arrive_have_the_gaps_they_arrived_with() {
    // A fast client: each record is read as soon as it lands.
    let t0 = Instant::now();
    let mut c = ArrivalClock::default();
    c.sample(1, t0);
    c.read_one(t0);
    c.sample(1, t0 + Duration::from_millis(30));
    c.read_one(t0 + Duration::from_millis(30));
    assert_eq!(c.gap_before_last(), Some(Duration::from_millis(30)));
    // Read before any sample saw it: stamped when read.
    c.read_one(t0 + Duration::from_millis(45));
    assert_eq!(c.gap_before_last(), Some(Duration::from_millis(15)));
}

#[test]
fn a_count_that_went_down_unseen_starts_again_from_the_queue() {
    // Records read that the clock did not see go: it resyncs to what is
    // queued now instead of stamping later records with old times.
    let t0 = Instant::now();
    let mut c = ArrivalClock::default();
    c.sample(10, t0);
    let t1 = t0 + Duration::from_millis(500);
    c.sample(3, t1);
    c.read_one(t1);
    c.read_one(t1);
    assert_eq!(c.gap_before_last(), Some(Duration::ZERO));
    c.read_one(t1);
    // The queue is empty now; the next record is stamped when read.
    c.read_one(t1 + Duration::from_millis(120));
    assert_eq!(c.gap_before_last(), Some(Duration::from_millis(120)));
}

#[test]
fn nothing_read_yet_means_no_gap() {
    let mut c = ArrivalClock::default();
    assert_eq!(c.gap_before_last(), None);
    c.read_one(Instant::now());
    assert_eq!(c.gap_before_last(), None, "one record has no gap in front of it");
}
