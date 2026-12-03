// `detach-client -a -t X` detaches every client but X (tmux
// cmd-detach-client.c: `loop->session != NULL && loop != tc`). psmux used to
// exclude only the sending connection, which for a CLI caller is no client at
// all, so X went too.

use super::*;
use crate::types::ClientInfo;

fn client(id: u64, pid: u32) -> ClientInfo {
    ClientInfo {
        id,
        width: 120,
        height: 29,
        connected_at: std::time::Instant::now(),
        last_activity: std::time::Instant::now(),
        tty_name: crate::types::client_tty_name(id, Some(pid)),
        is_control: false,
        termfeatures: crate::terminal_features::TerminalFeatures::from_bits(0xf),
        term: String::new(),
        last_session: None,
        pid,
        readonly: false,
        focused: false,
    }
}

fn app_with(clients: &[(u64, u32)]) -> AppState {
    let mut app = AppState::new("work".to_string());
    for (id, pid) in clients {
        app.client_registry.insert(*id, client(*id, *pid));
    }
    app.attached_clients = clients.len();
    app
}

const CLI: u64 = 99; // a one-shot CLI connection: not a registered client

#[test]
fn a_with_t_keeps_the_named_client() {
    let app = app_with(&[(1, 4100), (2, 4200), (3, 4300)]);
    let got = detach_others_targets(&app, CLI, Some("/dev/pts/4200"));
    let ids: Vec<u64> = got.iter().map(|(c, _)| *c).collect();
    assert_eq!(ids, vec![1, 3], "every client but /dev/pts/4200: {got:?}");
}

#[test]
fn a_with_t_accepts_the_tty_without_dev() {
    let app = app_with(&[(1, 4100), (2, 4200)]);
    let got = detach_others_targets(&app, CLI, Some("pts/4100"));
    let ids: Vec<u64> = got.iter().map(|(c, _)| *c).collect();
    assert_eq!(ids, vec![2], "{got:?}");
}

#[test]
fn a_without_t_from_the_cli_detaches_everyone() {
    let app = app_with(&[(1, 4100), (2, 4200)]);
    let got = detach_others_targets(&app, CLI, None);
    assert_eq!(got.len(), 2, "{got:?}");
}

#[test]
fn a_from_an_attached_sender_keeps_the_sender_and_the_target() {
    let app = app_with(&[(1, 4100), (2, 4200), (3, 4300)]);
    let got = detach_others_targets(&app, 1, Some("/dev/pts/4300"));
    let ids: Vec<u64> = got.iter().map(|(c, _)| *c).collect();
    assert_eq!(ids, vec![2], "{got:?}");
}

#[test]
fn resolve_falls_back_to_the_connection_id() {
    let app = app_with(&[(7, 0)]);
    // pid 0 lists the client under its connection id.
    assert_eq!(resolve_detach_target(&app, "/dev/pts/7"), Some(7));
    assert_eq!(resolve_detach_target(&app, "/dev/pts/8"), None);
}
