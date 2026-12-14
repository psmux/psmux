// #605: with a slow shell (a pwsh $PROFILE of 4 to 5 s) the pool must not
// surge.
//
// WHAT WAS MEASURED (4 CPU farm VM, tests/repro_issue605_slow_profile_many_sessions.ps1,
// profile 2.5 s CPU + 1.5 s sleep, eight sessions of nine panes, PSMUX_WARM_TRACE):
// 208 spares spawned for 72 panes, 110 of them trimmed by "surge over" before
// anyone used them, total CPU at 100% for the whole run, and single splits
// waited 32 s and 40 s for their prompt. Every spare went ready through the
// 1.5 s backstop with a blank screen, and the pool never looked again, so it
// could not know its shell was slow.
//
// The decisions under test are pure: the pool learns the boot time from its
// spares (`WarmPool::refresh_all`, `WarmPool::learn_boot`) and a slow shell
// turns the surge off (`WarmPool::is_surging`, `effective_target`).

use crate::types::{WarmPool, WARM_POOL_SURGE_MAX, WARM_SLOW_BOOT};
use std::time::{Duration, Instant};

fn spare605(pane_id: usize, age: Duration) -> crate::types::WarmPane {
    let (master, writer) = crate::util::stub_pane_pty(portable_pty::PtySize {
        rows: 30,
        cols: 120,
        pixel_width: 0,
        pixel_height: 0,
    });
    let now = Instant::now();
    let born = now.checked_sub(age).unwrap_or(now);
    crate::types::WarmPane {
        master,
        writer,
        child: crate::util::StubChild::running(),
        term: std::sync::Arc::new(std::sync::Mutex::new(vt100::Parser::new(30, 120, 100))),
        data_version: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        cursor_shape: std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0)),
        bell_pending: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cpr_pending: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        color_query_pending: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0)),
        child_pid: None,
        pane_id,
        rows: 30,
        cols: 120,
        output_ring: std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new())),
        spawned_at: born,
        ready: false,
        last_dv: 0,
        last_change: born,
        trace_settled: false,
        ready_via_backstop: false,
        shows_text: false,
        text_after: None,
        measures_boot: true,
        spawn_cwd: None,
        host_colors: None,
    }
}

/// What the reader thread does when the shell draws its prompt.
fn draw_prompt(wp: &crate::types::WarmPane) {
    wp.term.lock().unwrap().process(b"PS C:\\> ");
    wp.data_version.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Two claims close together: a run, which opens a surge on a fast shell.
fn run_of_two(pool: &mut WarmPool) {
    pool.note_claim(true);
    pool.note_claim(true);
}

#[test]
fn issue605_fast_shell_still_surges() {
    // The #661 behaviour is kept for a shell that boots fast.
    let mut pool = WarmPool::new(3);
    let wp = spare605(1, Duration::from_millis(400));
    draw_prompt(&wp);
    pool.push(wp);
    pool.refresh_all(Instant::now());
    assert!(!pool.slow_shell(), "a prompt at 400 ms is a fast shell");
    run_of_two(&mut pool);
    assert!(pool.is_surging());
    assert_eq!(pool.effective_target(false), WARM_POOL_SURGE_MAX);
}

#[test]
fn issue605_blank_spares_past_slow_boot_turn_surge_off() {
    // The backstop calls these spares ready at 1.5 s; the pool must keep
    // looking, and spares still blank at WARM_SLOW_BOOT mean a slow shell.
    let mut pool = WarmPool::new(3);
    pool.push(spare605(1, WARM_SLOW_BOOT + Duration::from_millis(100)));
    pool.refresh_all(Instant::now());
    assert!(pool.iter().next().unwrap().ready, "backstop readiness is unchanged");
    assert!(!pool.slow_shell(), "one slow boot is not a verdict");
    pool.refresh_all(Instant::now());
    assert!(!pool.slow_shell(), "the same spare does not vote twice");
    pool.push(spare605(2, WARM_SLOW_BOOT + Duration::from_millis(50)));
    pool.refresh_all(Instant::now());
    assert!(pool.slow_shell(), "two spares blank for longer than WARM_SLOW_BOOT");
    run_of_two(&mut pool);
    assert!(!pool.is_surging(), "a slow shell must not surge");
    assert_eq!(pool.effective_target(false), 3, "the target stays the configured depth");
}

#[test]
fn issue605_prompt_drawn_after_the_backstop_is_measured() {
    // The real case: ready through the backstop at 1.5 s, prompt at ~4 s.
    let mut pool = WarmPool::new(3);
    pool.push(spare605(1, Duration::from_millis(1600)));
    pool.push(spare605(2, Duration::from_millis(1600)));
    pool.refresh_all(Instant::now());
    assert!(pool.iter().all(|w| w.ready));
    assert!(!pool.slow_shell(), "1.6 s and blank is not yet a verdict");
    // Age them past the threshold, then draw the prompts.
    for wp in pool.iter_mut() {
        wp.spawned_at -= Duration::from_millis(2600);
        draw_prompt(wp);
    }
    pool.refresh_all(Instant::now());
    assert!(pool.slow_shell(), "prompts 4.2 s after spawn are a slow shell");
    run_of_two(&mut pool);
    assert!(!pool.is_surging());
}

#[test]
fn issue605_a_fast_boot_clears_the_verdict() {
    // The shell got faster (profile edited, machine quiet): surging comes back.
    let mut pool = WarmPool::new(3);
    pool.push(spare605(1, WARM_SLOW_BOOT + Duration::from_millis(500)));
    pool.push(spare605(2, WARM_SLOW_BOOT + Duration::from_millis(400)));
    pool.refresh_all(Instant::now());
    assert!(pool.slow_shell());
    let wp = spare605(3, Duration::from_millis(500));
    draw_prompt(&wp);
    pool.push(wp);
    pool.refresh_all(Instant::now());
    assert!(!pool.slow_shell(), "a prompt at 500 ms means the shell is fast again");
    run_of_two(&mut pool);
    assert!(pool.is_surging());
}

#[test]
fn issue605_each_boot_is_reported_once() {
    // A booted spare costs nothing per tick and does not keep re-voting.
    let mut pool = WarmPool::new(3);
    let wp = spare605(1, Duration::from_millis(300));
    draw_prompt(&wp);
    pool.push(wp);
    pool.refresh_all(Instant::now());
    assert!(pool.iter().next().unwrap().text_after.is_none(), "taken on first report");
    assert!(!pool.learn_boot(None, Duration::from_millis(10)), "young and blank is no verdict");
    pool.refresh_all(Instant::now());
    assert!(!pool.slow_shell());
}

#[test]
fn issue605_surge_spares_do_not_vote() {
    // A surge boots up to eight shells at once and they are slow because of
    // each other (4 s for a profile free pwsh on a 4 CPU VM). They must not
    // turn off the surge that made them slow.
    let mut pool = WarmPool::new(3);
    for id in 1..=4 {
        let mut wp = spare605(id, WARM_SLOW_BOOT + Duration::from_millis(900));
        wp.measures_boot = false;
        pool.push(wp);
    }
    pool.refresh_all(Instant::now());
    assert!(!pool.slow_shell(), "only spares spawned outside a surge measure the shell");
    run_of_two(&mut pool);
    assert!(pool.is_surging());
}

#[test]
fn issue605_one_fast_boot_between_slow_ones_resets_the_count() {
    let mut pool = WarmPool::new(3);
    assert!(!pool.learn_boot(Some(WARM_SLOW_BOOT + Duration::from_millis(1)), WARM_SLOW_BOOT));
    assert!(!pool.learn_boot(Some(Duration::from_millis(600)), Duration::from_millis(600)));
    assert!(!pool.learn_boot(Some(WARM_SLOW_BOOT + Duration::from_millis(1)), WARM_SLOW_BOOT));
    assert!(!pool.slow_shell(), "slow, fast, slow is not two in a row");
    assert!(pool.learn_boot(None, WARM_SLOW_BOOT + Duration::from_millis(1)));
    assert!(pool.slow_shell());
}
