// #798: `source-file` on the shared server (src/server/shared/source.rs,
// router.rs). The pure and thread local parts; the end to end checks are
// tests/test_issue798_shared_source_file.ps1.

use super::*;
use crate::server::shared::router::{self, Opening};

#[test]
fn source_file_is_a_command_the_shared_server_runs() {
    for name in ["source-file", "source"] {
        assert!(router::is_supported(name), "{name}");
        assert_eq!(router::first_unsupported(&format!("{name} -q x.conf")), None);
    }
    // a refused command later in the line still refuses the line
    assert_eq!(
        router::first_unsupported("source-file x.conf ; break-pane"),
        Some("break-pane".to_string())
    );
}

#[test]
fn a_source_jobs_header_lines_are_read_as_its_opening() {
    // SOURCE-JOB, then the command
    assert_eq!(
        router::parse_opening(b"AUTH k\nSOURCE-JOB\nnew-window -d\n"),
        Opening::Command { key: "k".into(), line: "new-window -d".into(), lines: 3 }
    );
    // SOURCE-JOB, CURRENT-FILE, then the command
    assert_eq!(
        router::parse_opening(b"AUTH k\nSOURCE-JOB\nCURRENT-FILE C:\\x y\\f.conf\nrename-window w\n"),
        Opening::Command { key: "k".into(), line: "rename-window w".into(), lines: 4 }
    );
    // the startup job's line, CURRENT-FILE, TARGET, then the command
    assert_eq!(
        router::parse_opening(b"AUTH k\nSOURCE-JOB STARTUP\nCURRENT-FILE f\nTARGET A:1\nkill-pane\n"),
        Opening::Command { key: "k".into(), line: "kill-pane".into(), lines: 5 }
    );
    // the command has not arrived yet
    assert_eq!(router::parse_opening(b"AUTH k\nSOURCE-JOB\n"), Opening::Undecided);
    assert_eq!(router::parse_opening(b"AUTH k\nSOURCE-JOB\nCURRENT-FILE f\n"), Opening::Undecided);
    // a refused command behind the header is still seen and refused
    match router::parse_opening(b"AUTH k\nSOURCE-JOB\nCURRENT-FILE f\nbreak-pane\n") {
        Opening::Command { line, .. } => assert_eq!(router::first_unsupported(&line), Some("break-pane".into())),
        other => panic!("{other:?}"),
    }
    // the header never makes a PERSISTENT or CONTROL opening
    assert!(matches!(
        router::parse_opening(b"AUTH k\nSOURCE-JOB\nPERSISTENT\n"),
        Opening::Command { .. }
    ));
    // openings without the header are read as before
    assert_eq!(
        router::parse_opening(b"AUTH k\nTARGET A:1\nnew-window\n"),
        Opening::Command { key: "k".into(), line: "new-window".into(), lines: 3 }
    );
    assert_eq!(router::parse_opening(b"AUTH k\nPERSISTENT\n"), Opening::Persistent { key: "k".into() });
}

#[test]
fn the_capture_notes_only_server_wide_writes_in_order() {
    let ((), writes) = capturing(|| {
        for line in [
            "set -g @a 1",
            "set @session-only 1",
            "setw -g mode-keys vi",
            "bind-key -T prefix r display hi",
            "set-hook -g after-new-window 'display x'",
            "setenv -g FOO bar",
            "set -t A -g status off",
            "rename-window x",
            "unbind C-b",
        ] {
            note_applied_line(line);
        }
    });
    let expected: Vec<String> = [
        "set -g @a 1",
        "setw -g mode-keys vi",
        "bind-key -T prefix r display hi",
        "set-hook -g after-new-window 'display x'",
        "setenv -g FOO bar",
        "set -t A -g status off",
        "unbind C-b",
    ]
    .iter()
    .flat_map(|l| router::global_writes(l))
    .collect();
    assert_eq!(writes, expected);
    // the session option and the plain command were not noted, and the
    // targeted global write lost its target
    assert_eq!(writes.len(), 7);
    assert!(!writes.iter().any(|w| w.contains("session-only") || w.contains("rename-window") || w.contains("-t")));
    // nothing is noted when no capture runs, and a capture starts empty
    note_applied_line("set -g @late 1");
    let ((), again) = capturing(|| ());
    assert!(again.is_empty());
}

#[test]
fn outside_the_shared_server_a_parse_notes_nothing() {
    // The default path's parse calls the gate on every line it applies; the
    // gate returns at once outside the shared server, so even with a capture
    // running on this thread nothing is noted.
    let mut app = crate::types::AppState::new("srcfile".to_string());
    let ((), writes) = capturing(|| {
        crate::config::parse_config_line(&mut app, "set -g @fromfile yes");
        crate::config::parse_config_line(&mut app, "bind-key x display hi");
    });
    assert!(writes.is_empty(), "{writes:?}");
    // and the line itself was applied as before
    assert_eq!(
        app.user_options.get("@fromfile").map(String::as_str),
        Some("yes")
    );
}

/// Every command of the catalog (`list-commands`) the router still refuses as
/// a line on a session's listener. Kept equal to section 11 of
/// docs/design/multi-session-server.md and to the gap list of
/// tests/test_issue798_shared_command_sweep.ps1 (which adds `new-pane`, a
/// psmux command outside tmux's catalog). attach-session, new-session and
/// start-server are the CLI's own; lock-client, lock-server, lock-session,
/// detach-client and suspend-client are answered by the CLI before any line
/// is sent, and the prompt history commands are unknown on the default
/// mode's listener too.
#[test]
fn the_commands_still_refused_are_the_documented_ones() {
    let refused: Vec<&str> = crate::server::helpers::TMUX_COMMANDS
        .iter()
        .map(|e| e.split(" (").next().unwrap_or(e))
        .filter(|name| !router::is_supported(name))
        .collect();
    assert_eq!(
        refused,
        vec![
            "attach-session", "break-pane", "choose-buffer", "clear-prompt-history", "customize-mode",
            "detach-client", "display-menu", "display-popup", "if-shell", "join-pane", "link-window",
            "lock-client", "lock-server", "lock-session", "move-pane", "move-window", "new-session",
            "pipe-pane", "rename-session", "run-shell", "show-prompt-history", "start-server",
            "suspend-client", "swap-window", "unlink-window", "wait-for",
        ]
    );
    // an alias is refused or served with its command
    for e in crate::server::helpers::TMUX_COMMANDS {
        if let Some((name, alias)) = e.split_once(" (") {
            let alias = alias.trim_end_matches(')');
            assert_eq!(router::is_supported(name), router::is_supported(alias), "{e}");
        }
    }
}
