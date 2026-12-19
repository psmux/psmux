// The shared server keeps cursor-style and cursor-blink per session
// (src/server/shared/cursor_env.rs): a session's write stays its own, the
// environment holds the server's values between sessions, and a new session
// starts from the server's values even when made inside another session's
// request (a hook's new-session).

use super::*;

fn code() -> u8 {
    crate::rendering::configured_cursor_code()
}

#[test]
fn a_session_write_stays_with_its_session() {
    let _g = crate::util::lock_test_env();
    let before = read();
    write(&[None, None]);
    *BASELINE.lock().unwrap() = None;
    init_baseline();

    let mut s: CursorEnv = baseline();
    let mut t: CursorEnv = baseline();

    // s runs `set -t s cursor-style bar`.
    enter(&s);
    std::env::set_var("PSMUX_CURSOR_STYLE", "bar");
    assert_eq!(code(), 6);
    leave(&mut s);
    assert_eq!(code(), 0, "between sessions the environment is the server's");

    // t has no cursor-style: its frame asks for none.
    enter(&t);
    assert_eq!(code(), 0, "t must not see s's cursor-style");
    leave(&mut t);

    // Back in s: bar again.
    enter(&s);
    assert_eq!(code(), 6);
    leave(&mut s);

    // A `set -g` is delivered to each session, and each keeps it.
    for own in [&mut s, &mut t] {
        enter(own);
        std::env::set_var("PSMUX_CURSOR_BLINK", "1");
        leave(own);
    }
    enter(&t);
    assert_eq!(crate::rendering::blink_only_mode(), Some(true));
    leave(&mut t);

    *BASELINE.lock().unwrap() = None;
    write(&before);
}

#[test]
fn a_new_session_starts_from_the_server_values() {
    let _g = crate::util::lock_test_env();
    let before = read();
    write(&[None, None]);
    *BASELINE.lock().unwrap() = None;
    init_baseline();

    let mut s: CursorEnv = baseline();
    // A hook of s makes a session while s runs with its own value.
    enter(&s);
    std::env::set_var("PSMUX_CURSOR_STYLE", "underline");
    let saved = begin_new_session();
    assert_eq!(code(), 0, "the new session's config starts from the server's values");
    // Its config sets nothing.
    let new_one = adopt(&saved);
    assert_eq!(new_one, [None, None]);
    assert_eq!(code(), 4, "s goes on with its own value");
    leave(&mut s);
    assert_eq!(s[0].as_deref(), Some("underline"));

    *BASELINE.lock().unwrap() = None;
    write(&before);
}
