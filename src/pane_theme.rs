//! A pane's light or dark, for `CSI ? 996 n` and for the reports a program
//! asks for with `CSI ? 2031 h`, as tmux 3.8 gives them.
//!
//! tmux's `window_pane_get_theme` (window.c:2795-2835 at tag 3.8) takes the
//! light or dark an outer terminal reported, then guesses from the pane's
//! background (`window_pane_get_bg`: its styles and its program's `OSC 11`,
//! then the outer terminal's background). `window_pane_send_theme_update`
//! (window.c:2838-2868) runs on every pass of the server loop
//! (server-client.c:1945-1949) and writes `CSI ? 997 ; 1 n` (dark) or
//! `CSI ? 997 ; 2 n` (light) to a pane that turned the reports on, when
//! something the answer depends on moved (`PANE_THEMECHANGED`) and the answer
//! is not the one the program was last told.
//!
//! Here the parser marks the moves inside the pane (`CSI ? 2031 h`, `OSC 11`,
//! `OSC 111`, the styles' background; `vt100::Screen::take_theme_changed`)
//! and whoever sees a mark, or a new report of the outer terminal's colours,
//! bumps one counter. The server loop looks at the panes only when the
//! counter moved, so a server whose programs never ask costs one atomic load
//! a pass. A report goes to the program the way a `CSI ? 996 n` reply does.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::types::{AppState, HostColors, Node, Pane};

/// Bumped by anything that may change a pane's light or dark. See the module
/// documentation.
static THEME_MOVES: AtomicU64 = AtomicU64::new(0);

/// Have the server loop look at the panes on its next pass.
pub(crate) fn request_check() {
    THEME_MOVES.fetch_add(1, Ordering::AcqRel);
    crate::types::wake_server_loop();
}

/// tmux's `colour_totheme` for a colour it knows (colour.c:347 at tag 3.8):
/// light when the three channels add up to more than 382.
pub(crate) fn rgb_is_dark((r, g, b): (u8, u8, u8)) -> bool {
    u16::from(r) + u16::from(g) + u16::from(b) <= 382
}

/// Whether a pane with this background is dark, as tmux's
/// `window_pane_get_theme` decides: the light or dark the outer terminal
/// reported (`CSI ? 997`), then the pane's own background, then the outer
/// terminal's. psmux always has an outer background, the Campbell one when no
/// client has reported any, where tmux has none and stays silent; so psmux
/// always answers, as it did before.
pub(crate) fn is_dark(host: &HostColors, pane_background: Option<(u8, u8, u8)>) -> bool {
    if let Some(dark) = host.dark {
        return dark;
    }
    pane_background.or(host.bg).is_none_or(rgb_is_dark)
}

/// The report for one light or dark.
pub(crate) fn report(dark: bool) -> &'static str {
    if dark { "\x1b[?997;1n" } else { "\x1b[?997;2n" }
}

/// What one pane's program is to be told, if anything: the light or dark
/// when it turned the reports on and it moved since it was last told.
/// Records the answer as told. A program that just turned the reports on is
/// told nothing, as tmux takes the light or dark at that point without
/// sending it (input.c:2084-2090 at tag 3.8).
pub(crate) fn update(screen: &mut vt100::Screen, host: &HostColors) -> Option<bool> {
    if !screen.theme_updates() {
        return None;
    }
    let dark = is_dark(host, screen.default_background());
    let last = screen.last_theme();
    screen.set_last_theme(dark);
    last.is_some_and(|was| was != dark).then_some(dark)
}

/// Write a report to each pane whose light or dark moved since its program
/// was last told. One atomic load while nothing moved.
pub(crate) fn send_updates(app: &mut AppState) {
    let moves = THEME_MOVES.load(Ordering::Acquire);
    if moves == app.theme_moves_seen {
        return;
    }
    app.theme_moves_seen = moves;
    let host = app.host_colors.clone().unwrap_or_else(HostColors::campbell);
    for window in &mut app.windows {
        walk_mut(&mut window.root, &mut |pane| send(pane, &host));
        for float in &mut window.floating {
            send(&mut float.pane, &host);
        }
    }
}

fn send(pane: &mut Pane, host: &HostColors) {
    use std::io::Write as _;
    let dark = match pane.live_parser().lock() {
        Ok(mut parser) => update(parser.screen_mut(), host),
        Err(_) => None,
    };
    if let Some(dark) = dark {
        // Delivered as the `CSI ? 996 n` reply is: injected into the pane's
        // console, then, when that cannot be done, written to its input
        // pipe. The Windows 10 inbox console host drops a CSI written to the
        // pipe (measured, see tests/test_issue597_reply_injection.ps1); the
        // newer hosts pass it on.
        let text = report(dark);
        let injected = pane
            .child_pid
            .is_some_and(|pid| crate::platform::mouse_inject::send_vt_reply(pid, text));
        if !injected {
            let _ = pane.writer.write_all(text.as_bytes());
            let _ = pane.writer.flush();
        }
    }
}

fn walk_mut(node: &mut Node, visit: &mut impl FnMut(&mut Pane)) {
    match node {
        Node::Leaf(pane) => visit(pane),
        Node::Split { children, .. } => {
            for child in children {
                walk_mut(child, visit);
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests-rs/test_pane_theme.rs"]
mod tests;
