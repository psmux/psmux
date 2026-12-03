// A client with neither -L nor -S inside a pane uses the server `$TMUX`
// names (tmux.c main(): the value up to its first comma is the socket path).
// psmux maps that path onto a namespace; these pin the mapping.

use super::*;

const DIR: &str = r"C:\Users\u\.psmux";

fn never(_: &str, _: u16) -> bool {
    panic!("the live test is only for a -S path")
}

#[test]
fn a_dash_l_pane_names_its_namespace() {
    assert_eq!(
        namespace_from_tmux_env("/tmp/psmux-7304/work,64152,0", DIR, never),
        Some(Some("work".to_string()))
    );
}

#[test]
fn a_default_pane_names_the_default_namespace() {
    assert_eq!(namespace_from_tmux_env("/tmp/psmux-12/default,5000,0", DIR, never), Some(None));
}

#[test]
fn a_path_in_the_data_dir_names_its_label() {
    let tmux = format!(r"{}\other,5000,0", DIR);
    assert_eq!(namespace_from_tmux_env(&tmux, DIR, never), Some(Some("other".to_string())));
}

#[test]
fn empty_or_comma_first_is_ignored() {
    assert_eq!(namespace_from_tmux_env("", DIR, never), None);
    assert_eq!(namespace_from_tmux_env(",123,0", DIR, never), None);
}

#[test]
fn a_dash_s_pane_is_adopted_when_its_namespace_has_the_port() {
    let path = r"C:\work\my.sock";
    let ns = hashed_namespace(path);
    let tmux = format!("{},4242,0", path);
    let got = namespace_from_tmux_env(&tmux, DIR, |n, port| n == ns && port == 4242);
    assert_eq!(got, Some(Some(ns.clone())));
}

#[test]
fn a_real_tmux_value_is_not_adopted() {
    // MSYS2 or Cygwin tmux running psmux.exe: a path psmux never made, and
    // no psmux session listens on its port.
    let got = namespace_from_tmux_env("/tmp/tmux-197108/default,1234,0", DIR, |_, _| false);
    assert_eq!(got, None);
}

#[test]
fn a_dash_s_value_without_a_port_is_not_adopted() {
    assert_eq!(namespace_from_tmux_env(r"C:\work\my.sock", DIR, |_, _| true), None);
    assert_eq!(namespace_from_tmux_env(r"C:\work\my.sock,x,0", DIR, |_, _| true), None);
}

#[test]
fn namespace_has_port_reads_only_that_namespace() {
    let dir = std::env::temp_dir().join(format!("psmux_tmux_env_socket_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("sock-0123456789abcdef__s.port"), "4242\n").unwrap();
    std::fs::write(dir.join("other__s.port"), "5555").unwrap();
    let d = dir.to_string_lossy().to_string();
    assert!(namespace_has_port(&d, "sock-0123456789abcdef", 4242));
    assert!(!namespace_has_port(&d, "sock-0123456789abcdef", 5555));
    assert!(!namespace_has_port(&d, "other", 4242));
    let _ = std::fs::remove_dir_all(&dir);
}
