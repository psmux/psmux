//! `env-shim` set and read back at run time. A CLI `set -g env-shim off`
//! was stored as a plain option and never reached `app.env_shim`, so new
//! windows kept the shim; `show-options -gv env-shim` printed nothing after a
//! config set it, as the getter had no arm.

use crate::server::options::{apply_set_option, get_option_value};
use crate::types::AppState;

#[test]
fn runtime_set_reaches_the_spawn_flag() {
    let mut app = AppState::new("t".to_string());
    assert!(app.env_shim);
    apply_set_option(&mut app, "env-shim", "off", false).unwrap();
    assert!(!app.env_shim);
    apply_set_option(&mut app, "env-shim", "on", false).unwrap();
    assert!(app.env_shim);
}

#[test]
fn show_options_reads_the_flag() {
    let mut app = AppState::new("t".to_string());
    assert_eq!(get_option_value(&app, "env-shim"), "on");
    app.env_shim = false; // as a config line leaves it
    assert_eq!(get_option_value(&app, "env-shim"), "off");
}

#[test]
fn env_shim_toggles_like_a_boolean() {
    assert!(crate::server::options::is_boolean_option("env-shim"));
}
