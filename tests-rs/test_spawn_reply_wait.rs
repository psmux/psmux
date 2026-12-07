use super::*;

// `new-window -P` and `split-window -P` wait for the server loop's reply.
// The wait was 2 s: a spawn that took longer (loaded machine, slow hook)
// printed NOTHING at exit 0 while the window was still created, which read as
// `new-window -P -F '#{window_name}'` giving an empty name.

#[test]
fn spawn_reply_wait_outlasts_a_slow_spawn() {
    // The old bound was 2 s; a spawn on a loaded Windows 10 VM was measured
    // at up to 19 s before its reply was due.
    assert!(SPAWN_REPLY_WAIT >= Duration::from_secs(30), "{:?}", SPAWN_REPLY_WAIT);
}

#[test]
fn reply_after_more_than_two_seconds_is_kept() {
    let (tx, rx) = mpsc::channel::<String>();
    let loop_thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(2300));
        let _ = tx.send("t:3|pwsh".to_string());
    });
    let got = recv_spawn_reply(&rx, SPAWN_REPLY_WAIT);
    loop_thread.join().unwrap();
    assert_eq!(got, Ok("t:3|pwsh".to_string()));
}

#[test]
fn timeout_is_an_error_not_silence() {
    let (_tx, rx) = mpsc::channel::<String>();
    let got = recv_spawn_reply(&rx, Duration::from_millis(50));
    assert_eq!(got, Err(Some("no response from server (timed out)".to_string())));
}

#[test]
fn dropped_request_returns_at_once_without_text() {
    let (tx, rx) = mpsc::channel::<String>();
    drop(tx);
    let start = std::time::Instant::now();
    let got = recv_spawn_reply(&rx, SPAWN_REPLY_WAIT);
    assert_eq!(got, Err(None));
    assert!(start.elapsed() < Duration::from_secs(1));
}
