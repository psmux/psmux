// #798 shared server: the timed parts of run_server's loop that no request
// drives. The shared session loop had neither the status-interval timer nor
// the display-panes timeout, so in shared mode a strftime clock on the status
// line froze and the display-panes overlay never cleared (suites
// test_issue232_status_interval, test_issue143_display_panes_clear,
// test_issue72_display_panes_parity).

use super::{session_timers, SessionLoop};
use crate::types::{AppState, Mode};
use std::time::{Duration, Instant};

fn session() -> (AppState, SessionLoop) {
    let app = AppState::new("timers".to_string());
    let lp = SessionLoop::new(app.command_aliases.clone());
    (app, lp)
}

#[test]
fn display_panes_closes_after_display_panes_time() {
    let (mut app, mut lp) = session();
    app.display_panes_time_ms = 500;
    app.mode = Mode::PaneChooser { opened_at: Instant::now() };
    lp.state_dirty = false;
    session_timers(&mut app, &mut lp);
    assert!(matches!(app.mode, Mode::PaneChooser { .. }), "still open before its time");

    app.mode = Mode::PaneChooser { opened_at: Instant::now() - Duration::from_millis(600) };
    session_timers(&mut app, &mut lp);
    assert!(matches!(app.mode, Mode::Passthrough), "closed after display-panes-time");
    assert!(lp.state_dirty, "and a frame is owed to show it closed");
}

#[test]
fn status_interval_owes_a_frame_each_interval() {
    let (mut app, mut lp) = session();
    app.status_interval = 1;
    app.last_status_interval_fire = Instant::now();
    lp.state_dirty = false;
    session_timers(&mut app, &mut lp);
    assert!(!lp.state_dirty, "nothing owed inside the interval");

    app.last_status_interval_fire = Instant::now() - Duration::from_millis(1100);
    session_timers(&mut app, &mut lp);
    assert!(lp.state_dirty, "a fresh frame is owed once the interval passed");
    assert!(app.last_status_interval_fire.elapsed() < Duration::from_millis(500), "the timer was rearmed");

    lp.state_dirty = false;
    app.status_interval = 0;
    app.last_status_interval_fire = Instant::now() - Duration::from_secs(5);
    session_timers(&mut app, &mut lp);
    assert!(!lp.state_dirty, "status-interval 0 turns the timer off");
}

#[test]
fn a_persistent_reader_is_pushed_the_session_frames() {
    let (_app, mut lp) = session();
    let viewer = 0x7a11_0001u64;
    let attached = 0x7a11_0002u64;
    let rv = crate::types::register_directive_capture(viewer);
    let ra = crate::types::register_directive_capture(attached);
    lp.clients.insert(attached);
    lp.viewers.insert(viewer);
    lp.viewers.insert(attached);
    crate::server::shared::frame::push_to_session_clients(&mut lp, "{\"f\":1}", None);
    assert_eq!(rv.try_recv().ok().as_deref(), Some("{\"f\":1}"), "the reader got the frame");
    assert_eq!(ra.try_recv().ok().as_deref(), Some("{\"f\":1}"), "the attached client got it");
    assert!(ra.try_recv().is_err(), "once only, though it is in both sets");

    // #232 follow up: the same frame again is not pushed again.
    crate::server::shared::frame::push_to_session_clients(&mut lp, "{\"f\":1}", None);
    assert!(rv.try_recv().is_err(), "a byte for byte copy is not pushed to the reader");
    assert!(ra.try_recv().is_err(), "nor to the attached client");
    crate::server::shared::frame::push_to_session_clients(&mut lp, "{\"f\":2}", None);
    assert_eq!(rv.try_recv().ok().as_deref(), Some("{\"f\":2}"), "a changed frame is");
    assert_eq!(ra.try_recv().ok().as_deref(), Some("{\"f\":2}"));
    // refresh-client and attach clear what was delivered: the copy goes out.
    lp.pushed_keys.clear();
    crate::server::shared::frame::push_to_session_clients(&mut lp, "{\"f\":2}", None);
    assert_eq!(rv.try_recv().ok().as_deref(), Some("{\"f\":2}"), "after a clear the same frame is owed");
    crate::types::remove_directive_channel(viewer);
    crate::types::remove_directive_channel(attached);
}

// The overlay lines a script sends on a one shot connection (test_overlay_
// bugfixes, test_issue351_popup_default_shell, test_issue146) were refused
// by the shared router, though the dispatch has their arms: confirm-respond
// y left the prompt open, popup-input never reached the popup shell.
#[test]
fn overlay_lines_pass_the_shared_router() {
    use crate::server::shared::router;
    for line in [
        "confirm-respond y",
        "menu-select 0",
        "menu-navigate 1",
        "popup-input ZWNobwo=",
        "popup-input-raw cQ==",
        "overlay-close",
        "display-panes-select 1",
        "prompt-done 3",
        "customize-navigate 1",
        "customize-filter x",
    ] {
        assert_eq!(router::first_unsupported(line), None, "{line}");
    }
}
