// Issue #1127: a standby (__warm__) spawned its window 0 pane and its spare
// pool with the config as it was when it booted. The claim loads the config
// again, but respawned window 0 and the pool only when default-shell had
// changed, so `set -g env-shim off` written to ~/.psmux.conf in between left
// the claimed session's first window with the `env` function. The same held
// for allow-predictions and the two Claude Code options.
//
// These tests take the standby's spawn inputs, run the config line through
// the parser the claim's load_config uses, and ask claim_respawn what the
// claim does.

use super::*;

fn standby() -> crate::types::AppState {
    crate::types::AppState::new("__warm__".to_string())
}

/// The plan for a claim whose config reload parsed `config`.
fn plan_after(config: &str, env_adopted: bool, path_changed: bool) -> ClaimRespawn {
    let mut app = standby();
    let at_boot = pool_spawn_inputs(&app);
    crate::config::parse_config_content(&mut app, config);
    let now = pool_spawn_inputs(&app);
    claim_respawn(&at_boot, &now, env_adopted, path_changed)
}

#[test]
fn env_shim_off_in_the_config_respawns_window_0_and_the_pool() {
    let p = plan_after("set -g env-shim off\n", false, false);
    assert!(p.window0, "window 0 was spawned with env-shim on: {:?}", p);
    assert!(p.pool.is_some(), "the spares were spawned with env-shim on: {:?}", p);
}

#[test]
fn every_option_a_pane_takes_at_its_spawn_respawns_window_0() {
    for line in [
        "set -g env-shim off",
        "set -g allow-predictions on",
        "set -g claude-code-fix-tty off",
        "set -g claude-code-force-interactive off",
        "set -g default-shell cmd.exe",
    ] {
        let mut app = standby();
        let at_boot = pool_spawn_inputs(&app);
        crate::config::parse_config_content(&mut app, &format!("{}\n", line));
        let now = pool_spawn_inputs(&app);
        assert_ne!(at_boot, now, "`{}` must change a spawn input (the test assumes its default is the other value)", line);
        let p = claim_respawn(&at_boot, &now, false, false);
        assert!(p.window0 && p.pool.is_some(), "`{}`: {:?}", line, p);
    }
}

#[test]
fn an_unchanged_config_respawns_nothing() {
    let p = plan_after("set -g status-left hi\nset -g env-shim on\n", false, false);
    assert_eq!(p, ClaimRespawn { window0: false, window0_after_reply: false, pool: None });
}

#[test]
fn an_adopted_environment_alone_respawns_the_pool_only() {
    let p = plan_after("", true, false);
    assert!(!p.window0 && !p.window0_after_reply, "{:?}", p);
    assert_eq!(p.pool, Some("claim: client environment adopted"));
}

#[test]
fn a_path_change_alone_respawns_window_0_after_the_reply() {
    let p = plan_after("", true, true);
    assert!(!p.window0, "{:?}", p);
    assert!(p.window0_after_reply, "{:?}", p);
}

#[test]
fn a_spawn_option_and_a_path_change_respawn_window_0_once() {
    // The respawn before the reply already runs in the adopted environment,
    // so the PATH respawn after it would kill a second shell for nothing.
    let p = plan_after("set -g env-shim off\n", true, true);
    assert!(p.window0, "{:?}", p);
    assert!(!p.window0_after_reply, "{:?}", p);
    assert_eq!(p.pool, Some("claim: spawn options changed since the standby booted"));
}
