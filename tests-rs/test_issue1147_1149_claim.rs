// Issues #1147 and #1149: `start-server` command lists and the standby claim.
//
// #1147: `start-server ; source-file conf ; new-session -d` lost the bind-key
// lines of conf (and set-hook, and `set -g` of an option the config also
// sets). The claim reloads the config over a reset of key tables and hooks,
// and the list ran on the standby BEFORE that. The start-server now sends
// `claim-prepare`, which does that step first; the claim then skips it.
// Also, with another session in the namespace (or from a psmux pane), the
// list's commands before its `new-session` went to that other session; they
// are now pinned to the standby the list claims.
//
// #1149: `start-server ; new-session -d -x 200 -y 50` then `new-window`
// made a 120x29 window. The held claim now carries -x/-y and sets the
// session's area as a cold spawn's --init-size does.

use super::*;
use crate::commands::parse_command_line;

fn wire(line: &str) -> crate::util::ClaimArgs {
    let parts = parse_command_line(line);
    assert_eq!(parts.first().map(String::as_str), Some("claim-session"));
    let args: Vec<&str> = parts[1..].iter().map(String::as_str).collect();
    crate::util::parse_claim_args_full(&args)
}

#[test]
fn claim_line_carries_the_held_claim_size() {
    let parsed = wire("claim-session pi C:\\work -p normal -n w -x 200 -y 50 -E 4142");
    assert_eq!(parsed.positionals, vec!["pi", "C:\\work"]);
    assert_eq!(parsed.width, Some(200));
    assert_eq!(parsed.height, Some(50));
    assert_eq!(parsed.window_name.as_deref(), Some("w"));
    assert_eq!(parsed.env_inline.as_deref(), Some("4142"));
}

#[test]
fn claim_line_without_size_and_bad_sizes_carry_none() {
    let parsed = wire("claim-session pi C:\\work -p normal -E 41");
    assert_eq!((parsed.width, parsed.height), (None, None));
    // A value that is not a size never slides into the positionals.
    let parsed = wire("claim-session pi C:\\work -x 0 -y abc");
    assert_eq!((parsed.width, parsed.height), (None, None));
    assert_eq!(parsed.positionals, vec!["pi", "C:\\work"]);
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("psmux-t1147-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn pinned_route_goes_to_the_named_standby_only_when_pinned_and_up() {
    let dir = temp_dir("pin");
    let warm = crate::session::warm_base_for(Some("ns1147"));
    // Not up yet: no port file.
    assert_eq!(crate::session::pinned_standby_route(Some("ns1147"), &dir, Some(&warm), true), None);
    std::fs::write(dir.join(format!("{}.port", warm)), "1234").unwrap();
    assert_eq!(crate::session::pinned_standby_route(Some("ns1147"), &dir, Some(&warm), true), Some(warm.clone()));
    // Not pinned: ordinary routing (pane session, latest session) decides.
    assert_eq!(crate::session::pinned_standby_route(Some("ns1147"), &dir, Some(&warm), false), None);
    // Another namespace's standby is never adopted.
    assert_eq!(crate::session::pinned_standby_route(Some("other"), &dir, Some(&warm), true), None);
    assert_eq!(crate::session::pinned_standby_route(Some("ns1147"), &dir, None, true), None);
    let _ = std::fs::remove_dir_all(&dir);
}

fn has_root_binding(app: &AppState, key: &str) -> bool {
    crate::config::list_keys_entries(app)
        .iter()
        .any(|(table, k, _, _)| table == "root" && k == key)
}

/// The claim's config step on a standby whose list already ran: with
/// `claim-prepare` done it keeps the list's binding, hook and option; without
/// it (the plain warm claim) it reloads the config as before.
#[test]
fn prepared_claim_keeps_what_the_list_set() {
    let _g = crate::util::lock_test_env();
    let dir = temp_dir("cfg");
    let conf = dir.join("psmux.conf");
    std::fs::write(&conf, "set -g status-left CONF_LEFT\nbind-key -n M-c display-message FROM_CONF\n").unwrap();
    let saved_cfg = std::env::var_os("PSMUX_CONFIG_FILE");
    let saved_target = std::env::var_os("PSMUX_TARGET_SESSION");
    std::env::set_var("PSMUX_CONFIG_FILE", &conf);

    for prepared in [true, false] {
        let mut app = AppState::new("__warm__".to_string());
        if prepared {
            // What claim-prepare does when start-server's list begins.
            let step = claim_adopt_env_and_load_config(&mut app, None, None);
            app.claim_prepared = Some(step);
        } else {
            load_config(&mut app);
        }
        // The list: source-file of a file with these lines.
        crate::config::parse_config_content(
            &mut app,
            "bind-key -n M-s display-message BOUND_OK\nset-hook -g after-new-window 'display-message HOOK_OK'\nset -g status-left LIST_LEFT\n",
        );
        assert!(has_root_binding(&app, "M-s"));
        // The claim.
        app.session_name = "new".to_string();
        let _ = claim_config_step(&mut app, None, None);
        assert!(app.claim_prepared.is_none(), "the claim consumes the prepare");
        assert!(has_root_binding(&app, "M-c"), "the config's own binding is there either way");
        if prepared {
            assert!(has_root_binding(&app, "M-s"), "list bind-key survived the claim");
            assert!(app.hooks.contains_key("after-new-window"), "list set-hook survived the claim");
            assert_eq!(app.status_left, "LIST_LEFT", "list set -g wins over the config");
        } else {
            // A plain claim (no list ran on the standby) reloads the config.
            assert!(!has_root_binding(&app, "M-s"));
            assert_eq!(app.status_left, "CONF_LEFT");
        }
    }

    match saved_cfg {
        Some(v) => std::env::set_var("PSMUX_CONFIG_FILE", v),
        None => std::env::remove_var("PSMUX_CONFIG_FILE"),
    }
    match saved_target {
        Some(v) => std::env::set_var("PSMUX_TARGET_SESSION", v),
        None => std::env::remove_var("PSMUX_TARGET_SESSION"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
